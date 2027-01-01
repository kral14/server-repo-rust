use axum::{
    body::Body,
    extract::{Path as AxumPath, State},
    http::{header, Method, Request, StatusCode},
    Json,
};
use tower::ServiceExt;
use masterdeploy_rust::{
    applications,
    auth::{self, AuthConfig},
    create_app,
    deploy::{self, finalize_deploy, update_logs_helper},
    executor::MockCommandExecutor,
    models::*,
    servers, AppState,
};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;
use std::sync::Arc;
use tokio::sync::Barrier;
use uuid::Uuid;


fn write_fake_ssh_script(prefix: &str, _bat_content: &str, _sh_content: &str) -> std::path::PathBuf {
    let temp_dir = std::env::temp_dir();
    #[cfg(windows)]
    {
        let path = temp_dir.join(format!("{}_{}.bat", prefix, Uuid::new_v4()));
        std::fs::write(&path, _bat_content).unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_dir.join(format!("{}_{}.sh", prefix, Uuid::new_v4()));
        std::fs::write(&path, _sh_content).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }
}


async fn wait_for_handshake(path: &std::path::Path, timeout: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    false
}

async fn setup_test_db() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .expect("Failed to create in-memory db");

    auth::init_auth_tables(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS servers (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            ip TEXT NOT NULL,
            ssh_user TEXT NOT NULL,
            ssh_key TEXT NOT NULL,
            ssh_key_id TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ssh_keys (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT,
            private_key TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS applications (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            repo_url TEXT NOT NULL,
            branch TEXT NOT NULL,
            port INTEGER NOT NULL,
            server_id TEXT NOT NULL,
            status TEXT NOT NULL,
            env_vars TEXT,
            build_pack_type TEXT DEFAULT 'dockerfile',
            build_command TEXT,
            run_command TEXT,
            dockerfile_path TEXT,
            entrypoint TEXT,
            command TEXT,
            target TEXT,
            work_dir TEXT,
            privileged INTEGER DEFAULT 0,
            memory_limit TEXT,
            cpu_limit REAL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            last_commit_hash TEXT,
            tunnel_id TEXT,
            cloudflare_url TEXT,
            backup_cloudflare_url TEXT,
            backup_tunnel_id TEXT,
            cf_worker_url TEXT,
            deploy_type TEXT DEFAULT 'git',
            registry_image TEXT,
            auto_deploy_enabled INTEGER DEFAULT 0,
            auto_deploy_interval INTEGER DEFAULT 0,
            auto_deploy_timeout INTEGER DEFAULT 0,
            last_auto_deploy_check DATETIME,
            current_deployment_id TEXT,
            deploy_generation INTEGER DEFAULT 0
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS deployments (
            id TEXT PRIMARY KEY,
            application_id TEXT NOT NULL,
            status TEXT NOT NULL,
            logs TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            finished_at DATETIME
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS activity_logs (
            id TEXT PRIMARY KEY,
            action TEXT NOT NULL,
            status TEXT NOT NULL,
            module TEXT,
            user TEXT,
            application_id TEXT,
            server_id TEXT,
            details TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    pool
}

// ===========================================================================
// TEST 1: Argon2id Parol Saxlanması, Boşluqlar, Səhv Parol və Pozulmuş Heşlər
// ===========================================================================
#[tokio::test]
async fn test_argon2id_password_storage_async() {
    let password_with_spaces = "  gizli parol 123 \t ";
    
    // 1. Asinxron Argon2id heşləmə (Tokio worker bloklanmadan)
    let hash = auth::hash_password(password_with_spaces.to_string()).await.unwrap();
    assert!(hash.starts_with("$argon2"), "Heş formatı Argon2 standartına uyğun olmalıdır: {}", hash);

    // 2. Dəqiq eyni boşluqlu parol uğurla doğrulanmalıdır
    let valid = auth::verify_password(password_with_spaces.to_string(), hash.clone()).await;
    assert!(valid, "Dəqiq boşluqlu parol təsdiqlənməlidir");

    // 3. Trim edilmiş və ya dəyişdirilmiş parol rədd edilməlidir (parol trim edilmir!)
    let trimmed_attempt = auth::verify_password("gizli parol 123".to_string(), hash.clone()).await;
    assert!(!trimmed_attempt, "Trim edilmiş parol qəbul edilməməlidir, çünki orijinalda boşluqlar var idi");

    let wrong_attempt = auth::verify_password("tamamilə_səhv_parol".to_string(), hash.clone()).await;
    assert!(!wrong_attempt, "Yanlış parol rədd edilməlidir");

    // 4. Pozulmuş və ya formatı xətalı heş panika yaratmadan səssizcə 'false' qaytarmalıdır
    let corrupted_hash = "$argon2id$v=19$m=4096,t=3,p=1$tamamile_pozulmus_hash";
    let corrupted_res = auth::verify_password(password_with_spaces.to_string(), corrupted_hash.to_string()).await;
    assert!(!corrupted_res, "Pozulmuş heş panika verməməli, false qaytarmalıdır");

    let gibberish = "random_garbage_string_not_argon";
    let gibberish_res = auth::verify_password(password_with_spaces.to_string(), gibberish.to_string()).await;
    assert!(!gibberish_res, "Formatı pozulmuş sətir false qaytarmalıdır");
}

// ===========================================================================
// TEST 2: İlkin Admin Qurulması (Atomik, Bootstrap Sirri, DB Xətası)
// ===========================================================================
#[tokio::test]
async fn test_atomic_initial_admin_setup_and_bootstrap_secret() {
    let pool = setup_test_db().await;
    let mock_executor = Arc::new(MockCommandExecutor::new());
    let bootstrap_token = "md_boot_secure_token_xyz_12345".to_string();
    let auth_config = Arc::new(AuthConfig::new_with_token(Some(bootstrap_token.clone())));

    let state = AppState::new_with_executor(pool.clone(), mock_executor, auth_config.clone());
    let app = create_app(state.clone());

    // 1. Yanlış və ya çatışmayan bootstrap token ilə setup cəhdi rədd edilməlidir (403 Forbidden)
    let bad_setup_body = serde_json::json!({
        "username": "hacker",
        "password": "password123",
        "bootstrap_token": "wrong_token"
    }).to_string();

    let req_bad = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/setup")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-md-csrf", "1")
        .body(Body::from(bad_setup_body))
        .unwrap();

    let res_bad = app.clone().oneshot(req_bad).await.unwrap();
    assert_eq!(res_bad.status(), StatusCode::FORBIDDEN, "Yanlış bootstrap token ilə setup rədd edilməlidir");

    // 2. Paralel fərqli username sorğuları (Barrier ilə): Yalnız biri atomik olaraq uğurlu olmalıdır
    let barrier = Arc::new(Barrier::new(2));
    let t1_barrier = barrier.clone();
    let t2_barrier = barrier.clone();

    let app1 = app.clone();
    let app2 = app.clone();
    let token1 = bootstrap_token.clone();
    let token2 = bootstrap_token.clone();

    let h1 = tokio::spawn(async move {
        t1_barrier.wait().await;
        let body = serde_json::json!({
            "username": "admin_first",
            "password": "SecurePassword1!",
            "bootstrap_token": token1
        }).to_string();
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-md-csrf", "1")
            .body(Body::from(body))
            .unwrap();
        app1.oneshot(req).await.unwrap()
    });

    let h2 = tokio::spawn(async move {
        t2_barrier.wait().await;
        let body = serde_json::json!({
            "username": "admin_second",
            "password": "SecurePassword2!",
            "bootstrap_token": token2
        }).to_string();
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/setup")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-md-csrf", "1")
            .body(Body::from(body))
            .unwrap();
        app2.oneshot(req).await.unwrap()
    });

    let (res1, res2) = tokio::join!(h1, h2);
    let status1 = res1.unwrap().status();
    let status2 = res2.unwrap().status();

    let ok_count = (status1 == StatusCode::OK) as i32 + (status2 == StatusCode::OK) as i32;
    assert_eq!(ok_count, 1, "Eyni anda gələn setup sorğularından DƏQİQ BİRİ uğurlu olmalıdır! status1={}, status2={}", status1, status2);

    // 3. İstifadəçi cədvəlində cəmi 1 qeyd olmalıdır
    let user_count: i64 = sqlx::query_scalar("SELECT count(*) FROM users").fetch_one(&pool).await.unwrap();
    assert_eq!(user_count, 1, "İlkin quraşdırmadan sonra bazada dəqiq 1 istifadəçi olmalıdır");

    // 4. Uğurlu quraşdırmadan sonra bootstrap tokeni etibarsızlaşmalıdır (None olmalıdır)
    let current_token = auth_config.bootstrap_token.read().await.clone();
    assert!(current_token.is_none(), "Quraşdırma bitdikdən sonra bootstrap tokeni silinməlidir");
}

// ===========================================================================
// TEST 3: Sessiya, Cookie, CSRF, Rate Limiter və Çıxış (Logout)
// ===========================================================================
#[tokio::test]
async fn test_session_and_csrf_hardening() {
    let pool = setup_test_db().await;
    let mock_executor = Arc::new(MockCommandExecutor::new());
    let bootstrap_token = "md_boot_test_token".to_string();
    let auth_config = Arc::new(AuthConfig::new_with_token(Some(bootstrap_token.clone())));

    let state = AppState::new_with_executor(pool.clone(), mock_executor, auth_config.clone());
    let app = create_app(state.clone());

    // 1. Admin quraşdırırıq
    let setup_body = serde_json::json!({
        "username": "masteradmin",
        "password": "SuperSecretPassword123",
        "bootstrap_token": bootstrap_token
    }).to_string();

    let setup_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/setup")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-md-csrf", "1")
        .body(Body::from(setup_body))
        .unwrap();

    let setup_res = app.clone().oneshot(setup_req).await.unwrap();
    assert_eq!(setup_res.status(), StatusCode::OK);

    let cookie_header = setup_res.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
    assert!(cookie_header.contains("md_session="));
    assert!(cookie_header.contains("HttpOnly"));
    assert!(cookie_header.contains("SameSite=Lax"));

    let body_bytes = axum::body::to_bytes(setup_res.into_body(), 1024 * 64).await.unwrap();
    let json_val: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert!(json_val.get("token").is_none(), "Token cavabın JSON gövdəsində ifşa olunmamalıdır");
    assert_eq!(json_val["success"], true);

    let session_cookie = cookie_header.split(';').next().unwrap().to_string();

    // 2. CSRF Təhlükəsizliyi
    let server_body = serde_json::json!({
        "name": "Test Server",
        "ip": "192.168.1.100",
        "ssh_user": "root",
        "ssh_key": "dummy_key",
        "ssh_key_id": null
    }).to_string();

    let req_no_csrf = Request::builder()
        .method(Method::POST)
        .uri("/api/servers")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &session_cookie)
        .body(Body::from(server_body.clone()))
        .unwrap();

    let res_no_csrf = app.clone().oneshot(req_no_csrf).await.unwrap();
    assert_eq!(res_no_csrf.status(), StatusCode::FORBIDDEN, "CSRF başlığı olmadan mutasiya sorğusu 403 almalıdır");

    let req_with_csrf = Request::builder()
        .method(Method::POST)
        .uri("/api/servers")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &session_cookie)
        .header("x-md-csrf", "1")
        .body(Body::from(server_body))
        .unwrap();

    let res_with_csrf = app.clone().oneshot(req_with_csrf).await.unwrap();
    assert_eq!(res_with_csrf.status(), StatusCode::CREATED, "CSRF başlığı olduqda sorğu icra edilməlidir");

    // 3. Rate Limiter: 5 ardıcıl uğursuz giriş cəhdindən sonra 6-cı cəhd 429 Too Many Requests almalıdır
    let wrong_login_body = serde_json::json!({
        "username": "masteradmin",
        "password": "WrongPassword!"
    }).to_string();

    for i in 1..=5 {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-md-csrf", "1")
            .header("x-real-ip", "10.0.0.5")
            .body(Body::from(wrong_login_body.clone()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "Cəhd {}: 401 Unauthorized olmalıdır", i);
    }

    let req_6 = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-md-csrf", "1")
        .header("x-real-ip", "10.0.0.5")
        .body(Body::from(wrong_login_body))
        .unwrap();

    let res_6 = app.clone().oneshot(req_6).await.unwrap();
    assert_eq!(res_6.status(), StatusCode::TOO_MANY_REQUESTS, "5 uğursuz cəhddən sonra 429 Too Many Requests qaytarılmalıdır");

    // 4. Çıxış (Logout)
    let logout_req = Request::builder()
        .method(Method::POST)
        .uri("/api/auth/logout")
        .header(header::COOKIE, &session_cookie)
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();

    let logout_res = app.clone().oneshot(logout_req).await.unwrap();
    assert_eq!(logout_res.status(), StatusCode::OK);

    let clear_cookie = logout_res.headers().get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(clear_cookie.contains("Max-Age=0"), "Logout cookie-ni dərhal etibarsızlaşdırmalıdır (Max-Age=0)");

    let session_count: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions").fetch_one(&pool).await.unwrap();
    assert_eq!(session_count, 0, "Logout edildikdən sonra sessiya bazadan silinməlidir");
}

// ===========================================================================
// TEST 4: Dependency Injection ilə Şəbəkəsiz İcraçı (Mock CommandExecutor)
// ===========================================================================
#[tokio::test]
async fn test_executor_dependency_injection_no_real_network() {
    let pool = setup_test_db().await;
    let mock_executor = Arc::new(MockCommandExecutor::new());
    mock_executor.set_git_commit("https://github.com/myorg/custom-app", "fedcba9876543210commit").await;

    let server_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, created_at, updated_at) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
    )
    .bind(&server_id)
    .bind("Production Remote")
    .bind("10.50.0.1")
    .bind("ubuntu")
    .bind("dummy_private_key")
    .execute(&pool)
    .await
    .unwrap();

    let app_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&app_id)
    .bind("fintech-api")
    .bind("https://github.com/myorg/custom-app")
    .bind("main")
    .bind(8080)
    .bind(&server_id)
    .bind("stopped")
    .execute(&pool)
    .await
    .unwrap();

    let dep = deploy::trigger_deployment_impl(pool.clone(), mock_executor.clone(), app_id.clone(), false)
        .await
        .unwrap();

    assert_eq!(dep.status, "building");

    finalize_deploy(&pool, &(mock_executor.clone() as Arc<dyn masterdeploy_rust::executor::CommandExecutor>), &dep.id, &app_id, "success").await;

    let app: Application = sqlx::query_as("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(app.status, "running");
    assert_eq!(app.last_commit_hash.as_deref(), Some("fedcba9876543210commit"));
}

// ===========================================================================
// TEST 5: Deploy Paralelliyi, Barrier və Gecikmiş Köhnə İşçinin Qorunması
// ===========================================================================
#[tokio::test]
async fn test_deploy_concurrency_barrier_and_delayed_worker_protection() {
    let pool = setup_test_db().await;
    let mock_executor = Arc::new(MockCommandExecutor::new());

    let server_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, created_at, updated_at) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
    )
    .bind(&server_id)
    .bind("Test Server")
    .bind("10.0.0.2")
    .bind("root")
    .bind("fake_key")
    .execute(&pool)
    .await
    .unwrap();

    let app_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&app_id)
    .bind("cluster-service")
    .bind("https://github.com/org/repo")
    .bind("master")
    .bind(4000)
    .bind(&server_id)
    .bind("stopped")
    .execute(&pool)
    .await
    .unwrap();

    // 1. Barrier ilə eyni anda başlayan iki deploy
    let barrier = Arc::new(Barrier::new(2));
    let b1 = barrier.clone();
    let b2 = barrier.clone();

    let p1 = pool.clone();
    let p2 = pool.clone();
    let e1 = mock_executor.clone();
    let e2 = mock_executor.clone();
    let a1 = app_id.clone();
    let a2 = app_id.clone();

    let task1 = tokio::spawn(async move {
        b1.wait().await;
        deploy::trigger_deployment_impl(p1, e1, a1, false).await
    });

    let task2 = tokio::spawn(async move {
        b2.wait().await;
        deploy::trigger_deployment_impl(p2, e2, a2, false).await
    });

    let (res1, res2) = tokio::join!(task1, task2);
    let _dep1 = res1.unwrap().unwrap();
    let _dep2 = res2.unwrap().unwrap();

    let all_deps: Vec<(String, String)> = sqlx::query_as("SELECT id, status FROM deployments WHERE application_id = ? ORDER BY created_at ASC")
        .bind(&app_id)
        .fetch_all(&pool)
        .await
        .unwrap();

    assert_eq!(all_deps.len(), 2, "Bazada 2 deployment qeydi olmalıdır");
    assert!(
        all_deps.iter().any(|(_, s)| s == "cancelled"),
        "Əvvəlki deployment avtomatik 'cancelled' statusu almalıdır"
    );

    let cancelled_dep_id = all_deps.iter().find(|(_, s)| s == "cancelled").unwrap().0.clone();
    let active_dep_id = all_deps.iter().find(|(_, s)| s != "cancelled").unwrap().0.clone();

    // 2. Gecikmiş köhnə işçi (cancelled) gecikərək 'finalize_deploy' çağırır (status="success" kimi)
    let exec_trait: Arc<dyn masterdeploy_rust::executor::CommandExecutor> = mock_executor.clone();
    finalize_deploy(&pool, &exec_trait, &cancelled_dep_id, &app_id, "success").await;

    let c_status: String = sqlx::query_scalar("SELECT status FROM deployments WHERE id = ?")
        .bind(&cancelled_dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(c_status, "cancelled", "Ləğv olunmuş gecikmiş işçi statusunu 'success' edə bilməz!");

    let app_status: String = sqlx::query_scalar("SELECT status FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(app_status, "deploying", "Ləğv olunmuş işçi tətbiqin statusunu dəyişə bilməz!");

    let _ = update_logs_helper(&pool, &cancelled_dep_id, "Gecikmiş zərərli loq mətni").await;
    let c_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&cancelled_dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!c_logs.contains("Gecikmiş zərərli loq mətni"), "Ləğv olunmuş deployment-in loquna yeni məlumat yazıla bilməz");

    finalize_deploy(&pool, &exec_trait, &active_dep_id, &app_id, "success").await;
    let final_app_status: String = sqlx::query_scalar("SELECT status FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(final_app_status, "running", "Yalnız ən son aktiv deploy tətbiqi 'running' edə bilər");

    let cancelled_list = mock_executor.get_cancelled_deployments().await;
    assert!(cancelled_list.contains(&cancelled_dep_id), "Ləğv edilən işçiyə cancellation siqnalı çatmalıdır");
}

// ===========================================================================
// TEST 6: SSH Açarlarının Heç Vaxt API-də İfşa Olunmaması
// ===========================================================================
#[tokio::test]
async fn test_ssh_key_never_leaked_in_api_responses() {
    let pool = setup_test_db().await;
    let state = AppState::new(pool.clone());

    let super_secret_private_key = "-----BEGIN OPENSSH PRIVATE KEY-----\nSUPER_TOP_SECRET_CONTENT_NEVER_LEAK\n-----END OPENSSH PRIVATE KEY-----";

    let server_input = CreateServerInput {
        name: "Confidential Prod Server".to_string(),
        ip: "10.0.0.50".to_string(),
        ssh_user: "devops".to_string(),
        ssh_key: super_secret_private_key.to_string(),
        ssh_key_id: None,
    };

    let (status, Json(server_res)) = servers::create_server(State(state.clone()), Json(server_input)).await.unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(server_res.name, "Confidential Prod Server");

    let server_json = serde_json::to_string(&server_res).unwrap();
    assert!(!server_json.contains("SUPER_TOP_SECRET"), "create_server cavabında şəxsi açar sızmamalıdır!");
    assert!(!server_json.contains("\"ssh_key\":"), "create_server cavabında ssh_key sahəsi olmamalıdır!");

    let Json(get_res) = servers::get_server(State(state.clone()), AxumPath(server_res.id.clone())).await.unwrap();
    let get_json = serde_json::to_string(&get_res).unwrap();
    assert!(!get_json.contains("SUPER_TOP_SECRET"), "get_server cavabında şəxsi açar sızmamalıdır!");

    let Json(list_res) = servers::list_servers(State(state.clone())).await.unwrap();
    let list_json = serde_json::to_string(&list_res).unwrap();
    assert!(!list_json.contains("SUPER_TOP_SECRET"), "list_servers cavabında şəxsi açar sızmamalıdır!");

    let key_input = CreateSshKeyInput {
        name: "Deploy Key Alpha".to_string(),
        description: Some("Production deploy key".to_string()),
        private_key: super_secret_private_key.to_string(),
    };
    let (key_status, Json(key_res)) = servers::create_ssh_key(State(state.clone()), Json(key_input)).await.unwrap();
    assert_eq!(key_status, StatusCode::CREATED);

    let key_json = serde_json::to_string(&key_res).unwrap();
    assert!(!key_json.contains("SUPER_TOP_SECRET"), "create_ssh_key cavabında private_key sızmamalıdır!");

    let Json(keys_list) = servers::list_ssh_keys(State(state.clone())).await.unwrap();
    let keys_list_json = serde_json::to_string(&keys_list).unwrap();
    assert!(!keys_list_json.contains("SUPER_TOP_SECRET"), "list_ssh_keys cavabında private_key sızmamalıdır!");
}

// ===========================================================================
// TEST 7: Boş Açarla Redaktə Mövcud Açarı Silmir, Qoruyur
// ===========================================================================
#[tokio::test]
async fn test_empty_private_key_on_edit_preserves_existing_key() {
    let pool = setup_test_db().await;
    let state = AppState::new(pool.clone());

    let original_private_key = "-----BEGIN OPENSSH PRIVATE KEY-----\nMY_ORIGINAL_PRESERVED_KEY\n-----END OPENSSH PRIVATE KEY-----";

    let s_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, created_at, updated_at) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
    )
    .bind(&s_id)
    .bind("Database Node 1")
    .bind("10.0.0.10")
    .bind("admin")
    .bind(original_private_key)
    .execute(&pool)
    .await
    .unwrap();

    let update_input = UpdateServerInput {
        name: "Database Node 1 - Renamed".to_string(),
        ip: "10.0.0.11".to_string(),
        ssh_user: "dbadmin".to_string(),
        ssh_key: "   ".to_string(),
        ssh_key_id: None,
    };

    let res = servers::update_server(State(state.clone()), AxumPath(s_id.clone()), Json(update_input)).await;
    assert!(res.is_ok(), "Server yenilənməsi uğurlu olmalıdır");

    let preserved_key: String = sqlx::query_scalar("SELECT ssh_key FROM servers WHERE id = ?")
        .bind(&s_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(preserved_key, original_private_key, "Boş və ya boşluqlu açar redaktəsində mövcud açar silinməməlidir!");
}

// ===========================================================================
// TEST 8: Əmr İnyeksiyasının Həm Yaradılma Həm İcra Sərhədində Rədd Edilməsi
// ===========================================================================
#[tokio::test]
async fn test_command_injection_rejection_at_creation_and_boundary() {
    let pool = setup_test_db().await;
    let state = AppState::new(pool.clone());

    let dangerous_names = vec![
        "app; rm -rf /",
        "app && touch /tmp/pwned",
        "app | cat /etc/passwd",
        "app$(whoami)",
        "app`id`",
        "app\nmalicious",
        "-v /bad:/bad",
        "--privileged",
    ];

    for bad_name in dangerous_names {
        let input = CreateApplicationInput {
            name: bad_name.to_string(),
            repo_url: "https://github.com/test/repo".to_string(),
            branch: "main".to_string(),
            port: 3000,
            server_id: "local".to_string(),
            env_vars: None,
            build_pack_type: None,
            build_command: None,
            run_command: None,
            dockerfile_path: None,
            entrypoint: None,
            command: None,
            target: None,
            work_dir: None,
            privileged: None,
            memory_limit: None,
            cpu_limit: None,
            deploy_type: None,
            registry_image: None,
            auto_deploy_enabled: None,
            auto_deploy_interval: None,
            auto_deploy_timeout: None,
            container_port: None,
            build_context: None,
            health_path: None,
            health_expected_status: None,
            service_kind: None,
            build_mode: None,
            registry_username: None,
        };

        let res = applications::create_application(State(state.clone()), Json(input)).await;
        assert!(res.is_err(), "create_application '{}' adını qəbul etməməlidir!", bad_name);
    }
}

// ===========================================================================
// TEST 9: RealCommandExecutor Kontraktı — Lokal Saxta SSH ilə Doğrulama
// ===========================================================================
#[tokio::test]
async fn test_real_executor_contract_with_local_fake_ssh() {
    use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
    use masterdeploy_rust::models::Server;
    use masterdeploy_rust::ssh::TempKeyGuard;

    let temp_dir = std::env::temp_dir();
    let test_key_path = temp_dir.join(format!("test_key_{}.key", Uuid::new_v4()));
    let ready_file_path = temp_dir.join(format!("ready_contract_{}.flag", Uuid::new_v4()));
    let ready_file_str = ready_file_path.to_string_lossy().to_string();

    let bat_content = format!(r#"@echo off
setlocal
set KEY_FOUND=0
:loop
if "%~1"=="" goto after_loop
if "%~1"=="-i" (
    if exist "%~2" set KEY_FOUND=1
)
if "%~1"=="command_with_sleep" (
    echo [FAKE SSH] Streaming log before sleep...
    echo ready > "{}"
    powershell.exe -NoProfile -NonInteractive -Command "Start-Sleep -Seconds 3" >nul 2>&1
    echo [FAKE SSH] Finished sleep.
    exit /b 0
)
shift
goto loop
:after_loop
if "%KEY_FOUND%"=="1" (
    echo [FAKE SSH] Key verified successfully.
    echo [FAKE SSH] Command executed on remote target.
    exit /b 0
) else (
    echo [FAKE SSH ERROR] Key file missing or invalid.
    exit /b 1
)
"#, ready_file_str);

    let sh_content = format!(r#"#!/bin/sh
KEY_FOUND=0
for arg in "$@"; do
    if [ "$arg" = "command_with_sleep" ]; then
        echo "[FAKE SSH] Streaming log before sleep..."
        touch "{}"
        sleep 3
        echo "[FAKE SSH] Finished sleep."
        exit 0
    fi
done
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-i" ] && [ -f "$2" ]; then
        KEY_FOUND=1
        shift 2
    else
        shift
    fi
done
if [ "$KEY_FOUND" -eq 1 ]; then
    echo "[FAKE SSH] Key verified successfully."
    echo "[FAKE SSH] Command executed on remote target."
    exit 0
else
    echo "[FAKE SSH ERROR] Key file missing or invalid." >&2
    exit 1
fi
"#, ready_file_str);

    let fake_ssh_path = write_fake_ssh_script("fake_ssh", &bat_content, &sh_content);
    std::fs::write(&test_key_path, "TEST_PRIVATE_KEY_PAYLOAD").expect("Failed to write test key");

    let _guard1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _guard2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());
    let _guard3 = TempKeyGuard::new(ready_file_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let server = Server {
        id: "srv-contract-test".to_string(),
        name: "Test Srv".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "ubuntu".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let dep_id = format!("deploy-contract-{}", Uuid::new_v4());
    let _rx = executor.register_deployment(&dep_id).await;
    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));

    // 1. Streaming və gözləmə sınağı (handshake ilə yoxlanılır)
    let srv_clone = server.clone();
    let exec_clone = executor.clone();
    let key_str = test_key_path.to_string_lossy().to_string();
    let logs_clone = logs.clone();
    let dep_clone = dep_id.clone();

    let worker_handle = tokio::spawn(async move {
        exec_clone.run_ssh_stream(
            &srv_clone,
            &key_str,
            "command_with_sleep",
            logs_clone,
            &dep_clone,
            None,
        ).await
    });

    // Handshake gözləyirik: proses başladı və yuxuya getməzdən əvvəl flag faylını yaratdı
    assert!(
        wait_for_handshake(&ready_file_path, std::time::Duration::from_secs(5)).await,
        "Saxta SSH prosesi handshake flag faylını vaxtında yaratmalıdır"
    );

    // Gözləmə anında prosesin hələ də aktiv işlədiyini təsdiqləyirik
    assert!(
        !worker_handle.is_finished(),
        "Gözləmə əsnasında proses hələ bitməmiş, aktiv vəziyyətdə olmalıdır"
    );

    let res = tokio::time::timeout(std::time::Duration::from_secs(6), worker_handle).await;
    assert!(res.is_ok(), "Worker vaxtında tamamlanmalıdır");
    let stream_res = res.unwrap().unwrap();
    assert!(stream_res.is_ok(), "run_ssh_stream Ok qaytarmalıdır");
    assert_eq!(stream_res.unwrap(), true, "Uğurlu icra true qaytarmalıdır");

    let output = logs.lock().await.clone();
    assert!(output.contains("[FAKE SSH] Streaming log before sleep..."));
    assert!(output.contains("[FAKE SSH] Finished sleep."));
    executor.unregister_deployment(&dep_id).await;

    // 2. Qeyri-yuxu əmri (birbaşa key doğrulaması)
    let (code, stdout, _) = executor.run_ssh(
        &server,
        &test_key_path.to_string_lossy(),
        "uname -a",
    ).await.expect("run_ssh should succeed");
    assert_eq!(code, 0);
    assert!(stdout.contains("[FAKE SSH] Key verified successfully."));
}
// ===========================================================================
// TEST 10: Eyni Zaman Damğalı (Identical Timestamps) Deploy Sahiblik Qorunması
// ===========================================================================
#[tokio::test]
async fn test_deploy_ownership_identical_timestamps() {
    let pool = setup_test_db().await;
    let mock_executor = Arc::new(MockCommandExecutor::new());

    let server_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, created_at, updated_at) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
    )
    .bind(&server_id)
    .bind("Shared Server")
    .bind("10.10.0.5")
    .bind("deployer")
    .bind("ssh-rsa fake")
    .execute(&pool)
    .await
    .unwrap();

    let app_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, current_deployment_id, deploy_generation) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&app_id)
    .bind("order-service")
    .bind("https://github.com/myorg/orders")
    .bind("main")
    .bind(8090)
    .bind(&server_id)
    .bind("stopped")
    .bind(Option::<String>::None)
    .bind(0)
    .execute(&pool)
    .await
    .unwrap();

    // İki deploy yaradılır və hər ikisinə DƏQİQ EYNİ created_at damğası verilir
    let fixed_timestamp = "2026-11-03 12:00:00";
    let dep1_id = format!("dep1_{}", Uuid::new_v4());
    let dep2_id = format!("dep2_{}", Uuid::new_v4());

    sqlx::query(
        "INSERT INTO deployments (id, application_id, status, logs, created_at) VALUES (?, ?, 'building', 'Starting 1...', ?)"
    )
    .bind(&dep1_id)
    .bind(&app_id)
    .bind(fixed_timestamp)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO deployments (id, application_id, status, logs, created_at) VALUES (?, ?, 'building', 'Starting 2...', ?)"
    )
    .bind(&dep2_id)
    .bind(&app_id)
    .bind(fixed_timestamp)
    .execute(&pool)
    .await
    .unwrap();

    // İkinci deploy tətbiqin cari aktiv deployment_id-si kimi təyin olunur
    sqlx::query(
        "UPDATE applications SET current_deployment_id = ?, deploy_generation = 2, status = 'deploying' WHERE id = ?"
    )
    .bind(&dep2_id)
    .bind(&app_id)
    .execute(&pool)
    .await
    .unwrap();

    // İndi gecikmiş dep1 işçisi gəlib finalize_deploy çağırır
    let exec_dyn = mock_executor.clone() as Arc<dyn masterdeploy_rust::executor::CommandExecutor>;
    finalize_deploy(&pool, &exec_dyn, &dep1_id, &app_id, "success").await;

    // Yoxlayırıq: dep1 uğurla bitsə belə, application statusunu 'running'-ə çevirə BİLMƏMƏLİDİR!
    let app: Application = sqlx::query_as("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(app.status, "deploying", "Köhnə dep1 tətbiqin statusunu qanunsuz dəyişə bilməz!");
    assert_eq!(app.current_deployment_id.as_deref(), Some(dep2_id.as_str()));

    // İndi cari aktiv dep2 finalize_deploy çağırır
    finalize_deploy(&pool, &exec_dyn, &dep2_id, &app_id, "success").await;

    let app_after: Application = sqlx::query_as("SELECT * FROM applications WHERE id = ?")
        .bind(&app_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(app_after.status, "running", "Cari aktiv dep2 tətbiqi running etməlidir");
    assert_eq!(app_after.current_deployment_id.as_deref(), Some(dep2_id.as_str()));
}

// ===========================================================================
// TEST 11: Dəqiq Origin URL Parsing və Forwarded Header Spoofing Qorunması
// ===========================================================================
#[tokio::test]
async fn test_csrf_origin_strict_url_parsing_and_spoofing() {
    use axum::http::HeaderMap;

    let auth_config = AuthConfig::new()
        .with_allowed_origins(vec!["https://app.masterdeploy.com".to_string()])
        .with_trusted_proxies(vec!["10.0.0.1".parse().unwrap()]);

    let post = Method::POST;

    // 1. Saxta Origin-lər (substring və localhost hiylələri)
    let bad_origins = vec![
        "https://localhost.evil.com",
        "https://127.0.0.1.attacker.net",
        "https://myhost.com.evil.org:3000",
        "http://myhost.com:9999", // Səhv port
        "https://app.masterdeploy.com.attacker.com",
    ];

    for bad in bad_origins {
        let mut headers = HeaderMap::new();
        headers.insert("x-md-csrf", "csrf_valid_token".parse().unwrap());
        headers.insert(header::HOST, "myhost.com:3000".parse().unwrap());
        headers.insert(header::ORIGIN, bad.parse().unwrap());

        let res = auth::validate_csrf(&headers, &post, &auth_config);
        assert!(res.is_err(), "'{}' mənşəyi rədd edilməlidir!", bad);
    }

    // 2. Dəqiq qanuni Origin
    {
        let mut headers = HeaderMap::new();
        headers.insert("x-md-csrf", "csrf_valid_token".parse().unwrap());
        headers.insert(header::HOST, "myhost.com:3000".parse().unwrap());
        headers.insert(header::ORIGIN, "http://myhost.com:3000".parse().unwrap());

        let res = auth::validate_csrf(&headers, &post, &auth_config);
        assert!(res.is_ok(), "Dəqiq uyğun origin qəbul edilməlidir");
    }

    // 3. Konfiqurasiya edilmiş allowed_origins mənşəyi
    {
        let mut headers = HeaderMap::new();
        headers.insert("x-md-csrf", "csrf_valid_token".parse().unwrap());
        headers.insert(header::HOST, "myhost.com:3000".parse().unwrap());
        headers.insert(header::ORIGIN, "https://app.masterdeploy.com".parse().unwrap());

        let res = auth::validate_csrf(&headers, &post, &auth_config);
        assert!(res.is_ok(), "allowed_origins daxilindəki mənşə qəbul edilməlidir");
    }

    // 4. IP Spoofing və Rate Limiter qorunması:
    // Əgər socket ünvanı (peer_addr) etibarsızdırsa (məs: 192.168.1.50),
    // göndərilən X-Forwarded-For və X-Real-IP qulaqardına vurulmalıdır.
    let untrusted_peer: std::net::SocketAddr = "192.168.1.50:54321".parse().unwrap();
    let mut spoof_headers = HeaderMap::new();
    spoof_headers.insert("x-forwarded-for", "8.8.8.8".parse().unwrap());
    spoof_headers.insert("x-real-ip", "9.9.9.9".parse().unwrap());

    let extracted_ip = auth::extract_client_ip(&spoof_headers, Some(untrusted_peer), &auth_config);
    assert_eq!(extracted_ip, "192.168.1.50", "Etibarsız peer-dən gələn forwarded başlıqları rədd edilməlidir");

    // Fərqli saxta IP-lərlə gəlsə belə, bütün uğursuz cəhdlər həqiqi peer IP-yə yazılır
    for fake_ip in 0..5 {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", format!("1.2.3.{}", fake_ip).parse().unwrap());
        let client_ip = auth::extract_client_ip(&h, Some(untrusted_peer), &auth_config);
        auth_config.record_failed_attempt(&client_ip).await;
    }

    // 6-cı cəhd rate limiter tərəfindən bloklanmalıdır (429 Too Many Requests)
    let limit_check = auth_config.check_rate_limit(&extracted_ip).await;
    assert!(limit_check.is_err(), "Rate limiter saxta başlıqlarla aldadıla bilməməlidir");
    assert_eq!(limit_check.unwrap_err().0, axum::http::StatusCode::TOO_MANY_REQUESTS);

    // Əgər peer trusted_proxies siyahısındadırsa (10.0.0.1), forwarded header oxunur
    let trusted_peer: std::net::SocketAddr = "10.0.0.1:44321".parse().unwrap();
    let mut proxy_headers = HeaderMap::new();
    proxy_headers.insert("x-forwarded-for", "203.0.113.195, 10.0.0.1".parse().unwrap());

    let trusted_extracted = auth::extract_client_ip(&proxy_headers, Some(trusted_peer), &auth_config);
    assert_eq!(trusted_extracted, "203.0.113.195", "Etibarlı proksidən gələn real müştəri IP-si oxunmalıdır");
}

// ===========================================================================
// TEST 12: HTTP cancel endpoint -> Real Executor -> Saxta Prosesin Dayanması
// ===========================================================================
#[tokio::test]
async fn test_http_cancel_endpoint_terminates_silent_process_via_real_executor() {
    use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
    use masterdeploy_rust::models::Server;
    use masterdeploy_rust::ssh::TempKeyGuard;

    let pool = setup_test_db().await;
    let temp_dir = std::env::temp_dir();
    let test_key_path = temp_dir.join(format!("test_key_cancel_{}.key", Uuid::new_v4()));
    let ready_file_path = temp_dir.join(format!("ready_cancel_{}.flag", Uuid::new_v4()));
    let ready_file_str = ready_file_path.to_string_lossy().to_string();

    let bat_content = format!(r#"@echo off
setlocal
set KEY_FOUND=0
set CMD=
:loop
if "%~1"=="" goto after_loop
if "%~1"=="-i" (
    if exist "%~2" set KEY_FOUND=1
    shift
    shift
    goto loop
)
set CMD=%~1
shift
goto loop
:after_loop

if "%CMD%"=="command_silent_wait" (
    echo ready > "{}"
    powershell.exe -NoProfile -NonInteractive -Command "Start-Sleep -Seconds 30" >nul 2>&1
    exit /b 0
)
if "%KEY_FOUND%"=="1" (
    echo [FAKE SSH OK]
    exit /b 0
)
exit /b 1
"#, ready_file_str);

    let sh_content = format!(r#"#!/bin/sh
KEY_FOUND=0
CMD=""
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-i" ]; then
        if [ -f "$2" ]; then KEY_FOUND=1; fi
        shift 2
    else
        CMD="$1"
        shift
    fi
done
if [ "$CMD" = "command_silent_wait" ]; then
    touch "{}"
    sleep 30
    exit 0
fi
if [ "$KEY_FOUND" -eq 1 ]; then
    echo "[FAKE SSH OK]"
    exit 0
fi
exit 1
"#, ready_file_str);

    let fake_ssh_path = write_fake_ssh_script("fake_ssh_cancel", &bat_content, &sh_content);
    std::fs::write(&test_key_path, "KEY_PAYLOAD").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());
    let _g3 = TempKeyGuard::new(ready_file_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let auth_config = Arc::new(AuthConfig::new());
    let state = AppState::new_with_executor(pool.clone(), executor.clone(), auth_config.clone());

    // Admin və sessiya qururuq
    let raw_token = Uuid::new_v4().to_string();
    let token_hash = auth::hash_token(&raw_token);
    sqlx::query("INSERT INTO users (id, username, password_hash) VALUES (?, 'admin', 'hash')")
        .bind(Uuid::new_v4().to_string())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (token_hash, username) VALUES (?, 'admin')")
        .bind(&token_hash)
        .execute(&pool)
        .await
        .unwrap();

    let server_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES (?, 'Srv', '127.0.0.1', 'user', 'k')")
        .bind(&server_id)
        .execute(&pool)
        .await
        .unwrap();

    let app_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, current_deployment_id) VALUES (?, 'app', 'repo', 'main', 3000, ?, 'deploying', ?)")
        .bind(&app_id)
        .bind(&server_id)
        .bind("dep_silent_1")
        .execute(&pool)
        .await
        .unwrap();

    let deploy_id = "dep_silent_1".to_string();
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', 'Starting...')")
        .bind(&deploy_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    let _rx = executor.register_deployment(&deploy_id).await;
    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));

    let srv = Server {
        id: server_id.clone(),
        name: "Srv".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "user".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let exec_clone = executor.clone();
    let key_path_str = test_key_path.to_string_lossy().to_string();
    let logs_clone = logs.clone();
    let dep_id_clone = deploy_id.clone();
    let pool_clone = pool.clone();

    // 1. Silent prosesi işə salırıq (heç bir çıxış yazmır, 30 saniyə gözləyir)
    let worker_handle = tokio::spawn(async move {
        exec_clone.run_ssh_stream(
            &srv,
            &key_path_str,
            "command_silent_wait",
            logs_clone,
            &dep_id_clone,
            Some(pool_clone),
        ).await
    });

    // DETERMINISTIK HANDSHAKE: Prosesin başladığını və gözləməyə girdiyini flag faylı ilə təsdiqləyirik
    assert!(
        wait_for_handshake(&ready_file_path, std::time::Duration::from_secs(5)).await,
        "Saxta proses handshake flag faylını yarada bilmədi!"
    );

    // LƏĞV ANINDA SAXTA PROSESİN HƏLƏ DƏ AKTİV İŞLƏDİYİNİ AÇIQ ŞƏKİLDƏ YOXLAYIRIQ:
    assert!(
        !worker_handle.is_finished(),
        "Ləğv siqnalı göndərilərkən saxta proses hələ də aktiv işləyir vəziyyətdə olmalıdır!"
    );

    // 2. HTTP cancel endpoint çağırılır (Test BİRBAŞA signal_cancellation çağırmır!)
    let app = create_app(state.clone());
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/deploy/cancel/{}", deploy_id))
        .header(header::COOKIE, format!("md_session={}", raw_token))
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "HTTP cancel uğurlu olmalıdır (200 OK)");

    // 3. Qısa timeout (4 saniyə) ərzində silent prosesin dərhal dayandırıldığını və false qaytardığını yoxlayırıq
    let res = tokio::time::timeout(tokio::time::Duration::from_secs(4), worker_handle).await;
    assert!(res.is_ok(), "Uşaq proses 4 saniyə ərzində ləğv edilərək dayanmalıdır (Timeout)");
    let stream_res = res.unwrap().unwrap();
    assert_eq!(stream_res.unwrap(), false, "Ləğv edilən proses false qaytarmalıdır");

    // 4. DB-də statusun 'cancelled' olduğunu yoxlayırıq
    let dep_status: (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
        .bind(&deploy_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(dep_status.0, "cancelled");

    // 5. Artıq ləğv edilmiş və ya tamamlanmış deploy üçün təkrar HTTP cancel 409 Conflict qaytarmalıdır
    let app2 = create_app(state.clone());
    let req2 = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/deploy/cancel/{}", deploy_id))
        .header(header::COOKIE, format!("md_session={}", raw_token))
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();

    let resp2 = app2.oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::CONFLICT, "Artıq ləğv edilmiş deployment təkrar ləğv edilə bilməz");

    // 6. Tamamlanmış (success) deploy-un ləğvi də rədd edilməlidir
    let completed_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'success', 'Done')")
        .bind(&completed_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    let app3 = create_app(state.clone());
    let req3 = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/deploy/cancel/{}", completed_id))
        .header(header::COOKIE, format!("md_session={}", raw_token))
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();

    let resp3 = app3.oneshot(req3).await.unwrap();
    assert_eq!(resp3.status(), StatusCode::CONFLICT, "Uğurla tamamlanmış deploy ləğv edilə bilməz");
}
// ===========================================================================
// TEST 13: stdout/stderr Həyat Dövrü — Ayrı İzləmə və Burst Oxunması
// ===========================================================================
#[tokio::test]
async fn test_stdout_and_stderr_lifecycle_and_channel_burst() {
    use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
    use masterdeploy_rust::models::Server;
    use masterdeploy_rust::ssh::TempKeyGuard;

    let temp_dir = std::env::temp_dir();
    let test_key_path = temp_dir.join(format!("test_key_burst_{}.key", Uuid::new_v4()));

    let bat_content = r#"@echo off
setlocal
set CMD=
:loop
if "%~1"=="" goto after_loop
if "%~1"=="-i" (
    shift
    shift
    goto loop
)
set CMD=%~1
shift
goto loop
:after_loop

if "%CMD%"=="command_stdout_closed_stderr_burst" (
    for /L %%i in (1,1,50) do (
        echo [STDERR BURST LINE %%i] 1>&2
    )
    exit /b 0
)

if "%CMD%"=="command_stderr_closed_stdout_burst" (
    for /L %%i in (1,1,50) do (
        echo [STDOUT BURST LINE %%i]
    )
    exit /b 0
)
exit /b 1
"#;
    let sh_content = r#"#!/bin/sh
CMD=""
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-i" ]; then
        shift 2
    else
        CMD="$1"
        shift
    fi
done
if [ "$CMD" = "command_stdout_closed_stderr_burst" ]; then
    for i in $(seq 1 50); do
        echo "[STDERR BURST LINE $i]" >&2
    done
    exit 0
fi
if [ "$CMD" = "command_stderr_closed_stdout_burst" ]; then
    for i in $(seq 1 50); do
        echo "[STDOUT BURST LINE $i]"
    done
    exit 0
fi
exit 1
"#;
    let fake_ssh_path = write_fake_ssh_script("fake_ssh_burst", bat_content, sh_content);
    std::fs::write(&test_key_path, "KEY").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let server = Server {
        id: "s1".to_string(),
        name: "Srv".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "u".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // 1. stdout bağlanır (0 bayt çıxış verir), stderr 50 sətir böyük həcmdə yazır
    let logs1 = Arc::new(tokio::sync::Mutex::new(String::new()));
    let dep1 = format!("burst_1_{}", Uuid::new_v4());
    let _rx1 = executor.register_deployment(&dep1).await;

    let res1 = executor.run_ssh_stream(
        &server,
        &test_key_path.to_string_lossy(),
        "command_stdout_closed_stderr_burst",
        logs1.clone(),
        &dep1,
        None,
    ).await;

    assert!(res1.is_ok());
    assert_eq!(res1.unwrap(), true);
    let output1 = logs1.lock().await.clone();
    assert!(output1.contains("[STDERR BURST LINE 1]"), "İlk stderr sətri oxunmalıdır");
    assert!(output1.contains("[STDERR BURST LINE 50]"), "Sonuncu stderr sətri oxunmalıdır");
    executor.unregister_deployment(&dep1).await;

    // 2. stderr bağlanır, stdout 50 sətir yazır
    let logs2 = Arc::new(tokio::sync::Mutex::new(String::new()));
    let dep2 = format!("burst_2_{}", Uuid::new_v4());
    let _rx2 = executor.register_deployment(&dep2).await;

    let res2 = executor.run_ssh_stream(
        &server,
        &test_key_path.to_string_lossy(),
        "command_stderr_closed_stdout_burst",
        logs2.clone(),
        &dep2,
        None,
    ).await;

    assert!(res2.is_ok());
    assert_eq!(res2.unwrap(), true);
    let output2 = logs2.lock().await.clone();
    assert!(output2.contains("[STDOUT BURST LINE 1]"), "İlk stdout sətri oxunmalıdır");
    assert!(output2.contains("[STDOUT BURST LINE 50]"), "Sonuncu stdout sətri oxunmalıdır");
    executor.unregister_deployment(&dep2).await;
}

// ===========================================================================
// TEST 14: Bir Kanal Bağlandıqdan Sonra HTTP ilə Ləğv Edilmə
// ===========================================================================
#[tokio::test]
async fn test_http_cancel_after_channel_closes() {
    use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
    use masterdeploy_rust::models::Server;
    use masterdeploy_rust::ssh::TempKeyGuard;

    let pool = setup_test_db().await;
    let temp_dir = std::env::temp_dir();
    let test_key_path = temp_dir.join(format!("test_key_chan_cancel_{}.key", Uuid::new_v4()));
    let ready_file_path = temp_dir.join(format!("ready_chan_cancel_{}.flag", Uuid::new_v4()));
    let ready_file_str = ready_file_path.to_string_lossy().to_string();

    let bat_content = format!(r#"@echo off
setlocal
set CMD=
:loop
if "%~1"=="" goto after_loop
if "%~1"=="-i" (
    shift
    shift
    goto loop
)
set CMD=%~1
shift
goto loop
:after_loop

if "%CMD%"=="command_stdout_then_wait" (
    echo [FAKE SSH] Initial line before close
    echo ready > "{}"
    powershell.exe -NoProfile -NonInteractive -Command "Start-Sleep -Seconds 30" >nul 2>&1
    exit /b 0
)
exit /b 1
"#, ready_file_str);

    let sh_content = format!(r#"#!/bin/sh
CMD=""
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-i" ]; then
        shift 2
    else
        CMD="$1"
        shift
    fi
done
if [ "$CMD" = "command_stdout_then_wait" ]; then
    echo "[FAKE SSH] Initial line before close"
    touch "{}"
    sleep 30
    exit 0
fi
exit 1
"#, ready_file_str);

    let fake_ssh_path = write_fake_ssh_script("fake_ssh_chan_cancel", &bat_content, &sh_content);
    std::fs::write(&test_key_path, "KEY").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());
    let _g3 = TempKeyGuard::new(ready_file_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let auth_config = Arc::new(AuthConfig::new());
    let state = AppState::new_with_executor(pool.clone(), executor.clone(), auth_config.clone());

    let raw_token = Uuid::new_v4().to_string();
    let token_hash = auth::hash_token(&raw_token);
    sqlx::query("INSERT INTO users (id, username, password_hash) VALUES (?, 'admin', 'h')")
        .bind(Uuid::new_v4().to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (token_hash, username) VALUES (?, 'admin')")
        .bind(&token_hash).execute(&pool).await.unwrap();

    let app_id = Uuid::new_v4().to_string();
    let deploy_id = format!("dep_chan_{}", Uuid::new_v4());
    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, current_deployment_id) VALUES (?, 'app', '', 'main', 8080, 's', 'deploying', ?)")
        .bind(&app_id).bind(&deploy_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', 'Init')")
        .bind(&deploy_id).bind(&app_id).execute(&pool).await.unwrap();

    let _rx = executor.register_deployment(&deploy_id).await;
    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let srv = Server {
        id: "s".to_string(), name: "S".to_string(), ip: "127.0.0.1".to_string(),
        ssh_user: "u".to_string(), ssh_key: String::new(), ssh_key_id: None,
        created_at: String::new(), updated_at: String::new(),
    };

    let exec_clone = executor.clone();
    let key_str = test_key_path.to_string_lossy().to_string();
    let logs_clone = logs.clone();
    let dep_clone = deploy_id.clone();
    let pool_clone = pool.clone();

    let worker = tokio::spawn(async move {
        exec_clone.run_ssh_stream(
            &srv,
            &key_str,
            "command_stdout_then_wait",
            logs_clone,
            &dep_clone,
            Some(pool_clone),
        ).await
    });

    // Handshake gözləyirik
    assert!(
        wait_for_handshake(&ready_file_path, std::time::Duration::from_secs(5)).await,
        "Proses handshake flag faylını yarada bilmədi!"
    );

    // İlk sətir oxunana qədər gözləyirik
    for _ in 0..30 {
        let l = logs.lock().await;
        if l.contains("[FAKE SSH] Initial line before close") {
            break;
        }
        drop(l);
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
    }

    // İndi stdout oxundu amma proses hələ də aktiv gözləmədədir:
    assert!(
        !worker.is_finished(),
        "Kanal bağlandıqdan sonra proses hələ gözləmədə və aktiv olmalıdır!"
    );

    // HTTP cancel göndəririk
    let app = create_app(state.clone());
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/deploy/cancel/{}", deploy_id))
        .header(header::COOKIE, format!("md_session={}", raw_token))
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let res = tokio::time::timeout(tokio::time::Duration::from_secs(4), worker).await;
    assert!(res.is_ok(), "Kanal bağlandıqdan sonra ləğv edilən proses 4 saniyədə dayanmalıdır");
    assert_eq!(res.unwrap().unwrap().unwrap(), false);

    let final_log = logs.lock().await.clone();
    assert!(final_log.contains("[LƏĞV EDİLDİ]"));
    executor.unregister_deployment(&deploy_id).await;
}
// ===========================================================================
// TEST 15: İcra Future-i Abort Edildikdə Child və Temp Açarın Təmizlənməsi
// ===========================================================================
#[tokio::test]
async fn test_execution_future_aborted_cleans_up_child_and_key() {
    use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
    use masterdeploy_rust::models::Server;
    use masterdeploy_rust::ssh::TempKeyGuard;

    let temp_dir = std::env::temp_dir();
    let test_key_path = temp_dir.join(format!("test_key_abort_{}.key", Uuid::new_v4()));
    let ready_file_path = temp_dir.join(format!("ready_abort_{}.flag", Uuid::new_v4()));
    let ready_file_str = ready_file_path.to_string_lossy().to_string();

    let bat_content = format!(r#"@echo off
setlocal
set CMD=
:loop
if "%~1"=="" goto after_loop
if "%~1"=="-i" (
    shift
    shift
    goto loop
)
set CMD=%~1
shift
goto loop
:after_loop

if "%CMD%"=="command_silent_wait" (
    echo ready > "{}"
    powershell.exe -NoProfile -NonInteractive -Command "Start-Sleep -Seconds 30" >nul 2>&1
    exit /b 0
)
exit /b 0
"#, ready_file_str);

    let sh_content = format!(r#"#!/bin/sh
CMD=""
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-i" ]; then
        shift 2
    else
        CMD="$1"
        shift
    fi
done
if [ "$CMD" = "command_silent_wait" ]; then
    touch "{}"
    sleep 30
    exit 0
fi
exit 0
"#, ready_file_str);

    let fake_ssh_path = write_fake_ssh_script("fake_ssh_abort", &bat_content, &sh_content);
    std::fs::write(&test_key_path, "TEST_KEY_DATA").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(ready_file_path.to_string_lossy().to_string());
    let key_guard = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let srv = Server {
        id: "s".to_string(),
        name: "S".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "u".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let key_path_str = test_key_path.to_string_lossy().to_string();
    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let dep_id = format!("dep_abort_{}", Uuid::new_v4());
    let _rx = executor.register_deployment(&dep_id).await;

    let exec_clone = executor.clone();
    let dep_id_worker = dep_id.clone();
    let handle = tokio::spawn(async move {
        let _kg = key_guard; // Guard worker daxilində saxlanılır
        exec_clone.run_ssh_stream(
            &srv,
            &key_path_str,
            "command_silent_wait",
            logs,
            &dep_id_worker,
            None,
        ).await
    });

    // DETERMINISTIK HANDSHAKE: Prosesin başladığını və gözləməyə girdiyini təsdiqləyirik
    assert!(
        wait_for_handshake(&ready_file_path, std::time::Duration::from_secs(5)).await,
        "Proses handshake flag faylını yarada bilmədi!"
    );

    // Prosesin aktiv olduğunu yoxlayırıq
    assert!(
        !handle.is_finished(),
        "Abort siqnalı göndərilərkən proses aktiv olmalıdır!"
    );

    // Task gələcəyini (future) xaricdən zorla abort edirik
    handle.abort();
    let join_res = handle.await;
    assert!(join_res.unwrap_err().is_cancelled(), "Future abort edilmiş olmalıdır");

    // TempKeyGuard drop olunduğu üçün açar faylı dərhal silinməlidir
    assert!(!test_key_path.exists(), "Future abort olunduqda temp açar faylı avtomatik silinməlidir");
    executor.unregister_deployment(&dep_id).await;
}
// ===========================================================================
// TEST 16: Erkən Ləğv İtirilməməsi və 0 Sətirli finalize_deploy Təmizlənməsi
// ===========================================================================
#[tokio::test]
async fn test_pre_cancellation_and_zero_rows_unregister_cleanup() {
    use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
    use masterdeploy_rust::models::Server;
    use masterdeploy_rust::ssh::TempKeyGuard;

    let pool = setup_test_db().await;
    let temp_dir = std::env::temp_dir();
    let test_key_path = temp_dir.join(format!("test_key_pre_{}.key", Uuid::new_v4()));

    let fake_ssh_path = write_fake_ssh_script("fake_ssh_pre", "@echo off\nexit /b 0\n", "#!/bin/sh\nexit 0\n");
    std::fs::write(&test_key_path, "KEY").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let srv = Server {
        id: "s".to_string(),
        name: "S".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "u".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // 1. Proses başlamazdan əvvəl ləğv siqnalı gəlir
    let dep_pre_id = format!("dep_pre_{}", Uuid::new_v4());
    let _rx = executor.register_deployment(&dep_pre_id).await;
    executor.signal_cancellation(&dep_pre_id).await.unwrap();

    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let res = executor.run_ssh_stream(
        &srv,
        &test_key_path.to_string_lossy(),
        "echo hello",
        logs.clone(),
        &dep_pre_id,
        Some(pool.clone()),
    ).await;

    assert!(res.is_ok());
    assert_eq!(res.unwrap(), false, "Əvvəlcədən ləğv edilmiş proses başlamadan false qaytarmalıdır");
    let l = logs.lock().await.clone();
    assert!(l.contains("[LƏĞV EDİLDİ]"), "Erkən ləğv loqa yazılmalıdır");
    executor.unregister_deployment(&dep_pre_id).await;

    // 2. finalize_deploy rows_affected == 0 erkən dönüşündə də qeydiyyat təmizlənir
    let non_existent_dep = format!("dep_ghost_{}", Uuid::new_v4());
    let _ghost_rx = executor.register_deployment(&non_existent_dep).await;

    // DB-də belə bir deployment yoxdur, ona görə rows_affected == 0 olacaq
    let exec_dyn = executor.clone() as Arc<dyn masterdeploy_rust::executor::CommandExecutor>;
    finalize_deploy(&pool, &exec_dyn, &non_existent_dep, "ghost_app", "failed").await;

    // finalize_deploy çağırıldıqdan sonra unregister baş verdiyi üçün təkrar unregister heç bir xəta törətmir
    executor.unregister_deployment(&non_existent_dep).await;
}
