use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use masterdeploy_rust::{
    auth::{self, AuthConfig},
    create_app,
    executor::{CommandExecutor, MockCommandExecutor, RealCommandExecutor},
    models::Server,
    ssh::{self, TempKeyGuard},
    AppState,
};
use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tower::ServiceExt;
use uuid::Uuid;

static ENV_MUTEX: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn env_lock() -> &'static AsyncMutex<()> {
    ENV_MUTEX.get_or_init(|| AsyncMutex::new(()))
}

async fn setup_full_test_db(db_path: &Path) -> SqlitePool {
    let pool = masterdeploy_rust::db::init_db_at(db_path)
        .await
        .expect("init_db test mühitində uğurlu olmalıdır");
    pool
}

async fn setup_isolated_db() -> (SqlitePool, PathBuf, TempKeyGuard) {
    let dir = std::env::temp_dir().join(format!("md_pbb2_db_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");

    let opts = SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN finished_at DATETIME")
        .execute(&pool)
        .await;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS users (id TEXT PRIMARY KEY, username TEXT UNIQUE NOT NULL, password_hash TEXT NOT NULL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP);
         CREATE TABLE IF NOT EXISTS sessions (token_hash TEXT PRIMARY KEY, username TEXT NOT NULL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP);
         CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);"
    )
    .execute(&pool)
    .await
    .unwrap();

    (pool, dir, TempKeyGuard::new(String::new()))
}

fn write_fake_script(dir: &Path, name: &str, bat_body: &str, sh_body: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = sh_body;
        let p = dir.join(format!("{}.bat", name));
        std::fs::write(&p, bat_body).unwrap();
        p
    }
    #[cfg(not(windows))]
    {
        let _ = bat_body;
        let p = dir.join(format!("{}.sh", name));
        std::fs::write(&p, sh_body).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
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

const PUB_KEY_A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
const PUB_KEY_B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn count_temp_files_with_prefix(prefixes: &[&str]) -> usize {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            prefixes.iter().any(|p| name.starts_with(p))
        })
        .count()
}

#[tokio::test]
async fn test_b2_local_server_vs_127_0_0_1_routing_and_strict_local_rule() {
    let (pool, dir, _) = setup_isolated_db().await;
    let mock_exec = Arc::new(MockCommandExecutor::new());
    let executor: Arc<dyn CommandExecutor> = mock_exec.clone();

    let local_srv = Server {
        id: "srv-local".to_string(),
        name: "Local".to_string(),
        ip: "local".to_string(),
        ssh_user: "local".to_string(),
        ssh_key: "local".to_string(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let res_local = ssh::execute_server_command(
        &pool,
        &executor,
        &local_srv,
        "sudo echo LOCAL_OK",
        Duration::from_secs(5),
    )
    .await;
    assert!(res_local.is_ok(), "local server SSH tələb etmədən işləməlidir: {:?}", res_local);
    assert!(
        mock_exec.ssh_calls.lock().await.is_empty(),
        "local server HEÇ VAXT ssh_calls başlatmamalıdır!"
    );
    assert_eq!(
        mock_exec.local_calls.lock().await.len(),
        1,
        "local server run_local_shell vasitəsilə icra olunmalıdır"
    );

    // İndi 127.0.0.1 yoxlayaq: RealCommandExecutor::new() (strict) 127.0.0.1-i avtomatik local SAYMAMALIDIR!
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES ('srv-loop', 'Loopback', '127.0.0.1', 'ubuntu', '-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----', 'unverified')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let loopback_srv = Server {
        id: "srv-loop".to_string(),
        name: "Loopback".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "ubuntu".to_string(),
        ssh_key: "-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----".to_string(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let strict_exec: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::new());
    let err = ssh::execute_server_command(
        &pool,
        &strict_exec,
        &loopback_srv,
        "echo SHOULD_NOT_RUN",
        Duration::from_secs(5),
    )
    .await
    .expect_err("127.0.0.1 avtomatik local hesab edilməməli, host-key təsdiqi olmadan bloklanmalıdır");

    assert!(
        err.contains("SSH_HOST_KEY_UNVERIFIED"),
        "127.0.0.1 host-key yoxlamasından keçməlidir, alınan xəta: {}",
        err
    );

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b2_inline_and_ssh_key_id_resolution_via_fake_ssh_contract() {
    let (pool, dir, _) = setup_isolated_db().await;

    let bat = r#"@echo off
setlocal enabledelayedexpansion
set KEY_CONTENT=
set KH_OK=0
:loop
if "%~1"=="" goto done
if "%~1"=="-i" (
    if exist "%~2" (
        for /f "usebackq delims=" %%A in ("%~2") do set "KEY_CONTENT=!KEY_CONTENT! %%A"
    )
    shift
    shift
    goto loop
)
if "%~1"=="UserKnownHostsFile" (
    if exist "%~2" set KH_OK=1
    shift
    shift
    goto loop
)
set "ARG=%~1"
if "!ARG:~0,19!"=="UserKnownHostsFile=" (
    set "KHP=!ARG:~19!"
    if exist "!KHP!" set KH_OK=1
)
shift
goto loop
:done
if "!KH_OK!"=="0" (
    echo MISSING_KNOWN_HOSTS >&2
    exit /b 11
)
echo !KEY_CONTENT!
exit /b 0
"#;

    let sh = r#"#!/bin/sh
KEY_FILE=""
KH_OK=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        -i) KEY_FILE="$2"; shift 2 ;;
        UserKnownHostsFile=*) KH_PATH="${1#UserKnownHostsFile=}"; [ -f "$KH_PATH" ] && KH_OK=1; shift ;;
        *) shift ;;
    esac
done
if [ "$KH_OK" -ne 1 ]; then
    echo "MISSING_KNOWN_HOSTS" >&2
    exit 11
fi
cat "$KEY_FILE" | tr '\n' ' '
exit 0
"#;

    let fake_ssh = write_fake_script(&dir, "fake_ssh_key_verify", bat, sh);
    let executor: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::with_ssh_binary_strict(
        fake_ssh.to_string_lossy().into_owned(),
    ));

    let (_alg, fp, norm_pub) = ssh::compute_openssh_sha256_fingerprint(PUB_KEY_A).unwrap();

    // 1. Inline ssh_key ilə bağlantı
    let srv_inline_id = Uuid::new_v4().to_string();
    let inline_marker = "INLINE_UNIQUE_KEY_BODY_XYZ";
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, ssh_key_id, host_key_status, host_key_algorithm, host_key_fingerprint, host_key_public) VALUES (?, 'InlineSrv', '198.51.100.10', 'root', ?, NULL, 'trusted', 'ssh-ed25519', ?, ?)"
    )
    .bind(&srv_inline_id)
    .bind(format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----", inline_marker))
    .bind(&fp)
    .bind(&norm_pub)
    .execute(&pool)
    .await
    .unwrap();

    let srv_inline = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&srv_inline_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let (code1, out1, err1) = ssh::execute_server_command(&pool, &executor, &srv_inline, "echo ok", Duration::from_secs(5))
        .await
        .expect("Inline key ilə etibarlı bağlantı keçməlidir");
    assert_eq!(code1, 0, "stderr: {}", err1);
    assert!(
        out1.contains("END OPENSSH PRIVATE KEY") || out1.contains(inline_marker),
        "Inline açar məzmunu fake_ssh-ə ötürülməlidir, alınan: {}",
        out1
    );

    // 2. ssh_key_id ilə DB ssh_keys cədvəlindən həll (servers.ssh_key köhnə/boş olsa belə!)
    let key_id = Uuid::new_v4().to_string();
    let db_marker = "DB_KEY_ID_SECRET_MARKER_777";
    sqlx::query("INSERT INTO ssh_keys (id, name, private_key) VALUES (?, 'Prod Key', ?)")
        .bind(&key_id)
        .bind(format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----", db_marker))
        .execute(&pool)
        .await
        .unwrap();

    let srv_kid_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, ssh_key_id, host_key_status, host_key_algorithm, host_key_fingerprint, host_key_public) VALUES (?, 'KeyIdSrv', '198.51.100.11', 'ubuntu', 'OLD_STALE_INLINE_KEY', ?, 'trusted', 'ssh-ed25519', ?, ?)"
    )
    .bind(&srv_kid_id)
    .bind(&key_id)
    .bind(&fp)
    .bind(&norm_pub)
    .execute(&pool)
    .await
    .unwrap();

    let srv_kid = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = ?")
        .bind(&srv_kid_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let (code2, out2, err2) = ssh::execute_server_command(&pool, &executor, &srv_kid, "echo ok", Duration::from_secs(5))
        .await
        .expect("ssh_key_id ilə etibarlı bağlantı keçməlidir");
    assert_eq!(code2, 0, "stderr: {}", err2);
    assert!(
        !out2.contains("OLD_STALE_INLINE_KEY"),
        "ssh_key_id olduqda köhnə inline açar yox, DB açarı işlədilməlidir"
    );

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b2_host_key_full_lifecycle_unverified_probe_trust_mismatch_and_retrust() {
    let _guard = env_lock().lock().await;
    let (pool, dir, _) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;

    // Keyscan mode faylı: "A" və ya "B" qaytarır
    let mode_file = dir.join("keyscan_mode.txt");
    std::fs::write(&mode_file, "A").unwrap();

    let bat_ks = format!(
        "@echo off\nset /p MODE=<\"{}\"\nif \"%MODE%\"==\"B\" (\n  echo 198.51.100.20 {}\n) else (\n  echo 198.51.100.20 {}\n)\nexit /b 0\n",
        mode_file.display(),
        PUB_KEY_B,
        PUB_KEY_A
    );
    let sh_ks = format!(
        "#!/bin/sh\nMODE=$(cat \"{}\")\nif [ \"$MODE\" = \"B\" ]; then\n  echo \"198.51.100.20 {}\"\nelse\n  echo \"198.51.100.20 {}\"\nfi\nexit 0\n",
        mode_file.display(),
        PUB_KEY_B,
        PUB_KEY_A
    );
    let fake_keyscan = write_fake_script(&dir, "fake_keyscan", &bat_ks, &sh_ks);
    std::env::set_var("MASTERDEPLOY_SSH_KEYSCAN_BIN", fake_keyscan.to_string_lossy().into_owned());

    // Saxta SSH: known_hosts faylında A varsa (və mode A-dırsa) OK; mode B-dirsə "Host key verification failed" + exit 255
    let bat_ssh = format!(
        "@echo off\nsetlocal enabledelayedexpansion\nset /p MODE=<\"{}\"\nset KH_PATH=\n:loop\nif \"%~1\"==\"\" goto chk\nif \"%~1\"==\"UserKnownHostsFile\" (\n  set \"KH_PATH=%~2\"\n  shift\n  shift\n  goto loop\n)\nset \"ARG=%~1\"\nif \"!ARG:~0,19!\"==\"UserKnownHostsFile=\" (\n  set \"KH_PATH=!ARG:~19!\"\n)\nshift\ngoto loop\n:chk\nif not exist \"!KH_PATH!\" (\n  echo MISSING_KNOWN_HOSTS >&2\n  exit /b 255\n)\nif \"%MODE%\"==\"B\" (\n  findstr /C:\"AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\" \"!KH_PATH!\" >nul 2>&1\n  if !errorlevel! neq 0 (\n    echo Host key verification failed. >&2\n    echo REMOTE HOST IDENTIFICATION HAS CHANGED! >&2\n    exit /b 255\n  )\n)\necho OK\nexit /b 0\n",
        mode_file.display()
    );
    let sh_ssh = format!(
        "#!/bin/sh\nMODE=$(cat \"{}\")\nKH_PATH=\"\"\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    UserKnownHostsFile=*) KH_PATH=\"${{arg#UserKnownHostsFile=}}\" ;;\n  esac\ndone\nif [ \"$MODE\" = \"B\" ]; then\n  if ! grep -q \"AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\" \"$KH_PATH\" 2>/dev/null; then\n    echo \"Host key verification failed.\" >&2\n    echo \"REMOTE HOST IDENTIFICATION HAS CHANGED!\" >&2\n    exit 255\n  fi\nfi\necho OK\nexit 0\n",
        mode_file.display()
    );
    let fake_ssh = write_fake_script(&dir, "fake_ssh_hk", &bat_ssh, &sh_ssh);

    let executor: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::with_ssh_binary_strict(
        fake_ssh.to_string_lossy().into_owned(),
    ));
    let app = create_app(AppState::new_with_executor(
        pool.clone(),
        executor,
        Arc::new(AuthConfig::new()),
    ));

    // 1. Yeni server yarat -> unverified olmalıdır
    let create_req = Request::builder()
        .method(Method::POST)
        .uri("/api/servers")
        .header("Cookie", &cookie)
        .header("X-MD-CSRF", "1")
        .header("Content-Type", "application/json")
        .body(Body::from(serde_json::json!({
            "name": "HK Test Server",
            "ip": "198.51.100.20",
            "ssh_user": "root",
            "ssh_key": "-----BEGIN OPENSSH PRIVATE KEY-----\nTESTKEY\n-----END OPENSSH PRIVATE KEY-----",
            "ssh_key_id": null
        }).to_string()))
        .unwrap();
    let create_resp = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(create_resp.into_body(), usize::MAX).await.unwrap()
    ).unwrap();
    let server_id = created_json["id"].as_str().unwrap().to_string();
    assert_eq!(created_json["host_key_status"], "unverified");

    // 2. Probe çağır -> fingerprint gəlir, AMMA status hələ də unverified qalmalıdır (ssh-keyscan təkbaşına trust etmir!)
    let probe_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/servers/{}/host-key/probe", server_id))
        .header("Cookie", &cookie)
        .header("X-MD-CSRF", "1")
        .body(Body::empty())
        .unwrap();
    let probe_resp = app.clone().oneshot(probe_req).await.unwrap();
    assert_eq!(probe_resp.status(), StatusCode::OK);
    let probe_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(probe_resp.into_body(), usize::MAX).await.unwrap()
    ).unwrap();
    assert_eq!(probe_json["host_key_status"], "unverified");
    assert_eq!(probe_json["requires_user_confirmation"], true);
    let fp_a = probe_json["probed"]["fingerprint"].as_str().unwrap().to_string();
    let pub_a = probe_json["probed"]["public_key"].as_str().unwrap().to_string();

    // 3. Trust edilmədən əvvəl /check bloklanmalıdır (SSH_HOST_KEY_UNVERIFIED)
    let check_unverified = app.clone().oneshot(
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/servers/{}/check", server_id))
            .header("Cookie", &cookie)
            .body(Body::empty())
            .unwrap()
    ).await.unwrap();
    let check_unv_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(check_unverified.into_body(), usize::MAX).await.unwrap()
    ).unwrap();
    assert_eq!(check_unv_json["success"], false);
    assert_eq!(check_unv_json["host_key_error_code"], "SSH_HOST_KEY_UNVERIFIED");

    // 4. Saxta fingerprint ilə trust cəhdi rədd edilməlidir (400 Bad Request)
    let bad_trust = app.clone().oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/servers/{}/host-key/trust", server_id))
            .header("Cookie", &cookie)
            .header("X-MD-CSRF", "1")
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::json!({
                "fingerprint": "SHA256:WRONG_FP",
                "public_key": pub_a,
            }).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(bad_trust.status(), StatusCode::BAD_REQUEST);

    // 5. Düzgün fingerprint təsdiqi -> trusted olur və /check UĞURLU keçir
    let trust_resp = app.clone().oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/servers/{}/host-key/trust", server_id))
            .header("Cookie", &cookie)
            .header("X-MD-CSRF", "1")
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::json!({
                "fingerprint": fp_a,
                "public_key": pub_a,
                "algorithm": "ssh-ed25519"
            }).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(trust_resp.status(), StatusCode::OK);

    let check_ok = app.clone().oneshot(
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/servers/{}/check", server_id))
            .header("Cookie", &cookie)
            .body(Body::empty())
            .unwrap()
    ).await.unwrap();
    let check_ok_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(check_ok.into_body(), usize::MAX).await.unwrap()
    ).unwrap();
    assert_eq!(check_ok_json["success"], true);

    // 6. Server açarı B-yə dəyişdikdə -> bağlantı bloklanır, status 'mismatch' olur
    std::fs::write(&mode_file, "B").unwrap();
    let check_mismatch = app.clone().oneshot(
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/servers/{}/check", server_id))
            .header("Cookie", &cookie)
            .body(Body::empty())
            .unwrap()
    ).await.unwrap();
    let check_mm_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(check_mismatch.into_body(), usize::MAX).await.unwrap()
    ).unwrap();
    assert_eq!(check_mm_json["success"], false);
    assert_eq!(check_mm_json["host_key_error_code"], "SSH_HOST_KEY_MISMATCH");

    // 7. Adi /trust endpointi mismatch halında 409 Conflict qaytarmalıdır (ayrıca retrust lazımdır!)
    let (_, fp_b, pub_b) = ssh::compute_openssh_sha256_fingerprint(PUB_KEY_B).unwrap();
    let blocked_trust = app.clone().oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/servers/{}/host-key/trust", server_id))
            .header("Cookie", &cookie)
            .header("X-MD-CSRF", "1")
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::json!({
                "fingerprint": fp_b,
                "public_key": pub_b,
            }).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(blocked_trust.status(), StatusCode::CONFLICT);

    // 8. Ayrıca /retrust əməliyyatı -> yeni açarı təsdiqləyir və bağlantı yenidən açılır!
    let retrust_resp = app.clone().oneshot(
        Request::builder()
            .method(Method::POST)
            .uri(format!("/api/servers/{}/host-key/retrust", server_id))
            .header("Cookie", &cookie)
            .header("X-MD-CSRF", "1")
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::json!({
                "fingerprint": fp_b,
                "public_key": pub_b,
                "algorithm": "ssh-ed25519"
            }).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(retrust_resp.status(), StatusCode::OK);

    let check_after_retrust = app.clone().oneshot(
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/servers/{}/check", server_id))
            .header("Cookie", &cookie)
            .body(Body::empty())
            .unwrap()
    ).await.unwrap();
    let check_retrust_json: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(check_after_retrust.into_body(), usize::MAX).await.unwrap()
    ).unwrap();
    assert_eq!(check_retrust_json["success"], true);

    std::env::remove_var("MASTERDEPLOY_SSH_KEYSCAN_BIN");
    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b2_timeout_silent_process_kill_secret_masking_and_temp_cleanup() {
    let _guard = env_lock().lock().await;
    let (pool, dir, _) = setup_isolated_db().await;

    let before_keys = count_temp_files_with_prefix(&["temp_ssh_key_", "md_known_hosts_"]);

    // Token gizlətmə üçün
    let test_secret = "ghp_Batch2SecretLeakCheck987654";
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES ('github_token', ?)")
        .bind(test_secret)
        .execute(&pool)
        .await
        .unwrap();

    // 1. Səssiz proses timeout + kill + wait yoxlaması
    let flag_file = dir.join("silent_started.flag");
    let bat_sleep = format!(
        "@echo off\necho started > \"{}\"\npowershell.exe -NoProfile -NonInteractive -Command \"Start-Sleep -Seconds 20\" >nul 2>&1\nexit /b 0\n",
        flag_file.display()
    );
    let sh_sleep = format!(
        "#!/bin/sh\ntouch \"{}\"\nsleep 20\nexit 0\n",
        flag_file.display()
    );
    let fake_sleep = write_fake_script(&dir, "fake_ssh_silent", &bat_sleep, &sh_sleep);

    let (_alg, fp, norm_pub) = ssh::compute_openssh_sha256_fingerprint(PUB_KEY_A).unwrap();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_algorithm, host_key_fingerprint, host_key_public) VALUES ('srv-silent', 'Silent', '198.51.100.30', 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----', 'trusted', 'ssh-ed25519', ?, ?)"
    )
    .bind(&fp)
    .bind(&norm_pub)
    .execute(&pool)
    .await
    .unwrap();

    let srv_silent = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = 'srv-silent'")
        .fetch_one(&pool)
        .await
        .unwrap();

    let strict_timeout_exec: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::with_ssh_binary_strict(
        fake_sleep.to_string_lossy().into_owned(),
    ));

    let started = std::time::Instant::now();
    let timeout_res = ssh::execute_server_command(
        &pool,
        &strict_timeout_exec,
        &srv_silent,
        "sleep_cmd",
        Duration::from_millis(700),
    )
    .await;
    assert!(timeout_res.is_err(), "Səssiz proses timeout-a düşməlidir");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "Timeout sonrası child proses dərhal dayandırılmalı və wait edilməlidir"
    );

    // 2. Xəta çıxışından sirlərin maskalanması + exit != 0 halında RAII cleanup
    let bat_err = format!(
        "@echo off\necho fatal: auth failed for {} >&2\nexit /b 2\n",
        test_secret
    );
    let sh_err = format!(
        "#!/bin/sh\necho \"fatal: auth failed for {}\" >&2\nexit 2\n",
        test_secret
    );
    let fake_err = write_fake_script(&dir, "fake_ssh_secret_err", &bat_err, &sh_err);
    let strict_err_exec: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::with_ssh_binary_strict(
        fake_err.to_string_lossy().into_owned(),
    ));

    let err_out = ssh::execute_server_command(
        &pool,
        &strict_err_exec,
        &srv_silent,
        "fail_cmd",
        Duration::from_secs(5),
    )
    .await
    .expect("Exit code 2 Ok((2, stdout, stderr)) qaytarmalıdır");
    assert_eq!(err_out.0, 2);
    assert!(
        !err_out.2.contains(test_secret),
        "GitHub tokeni stderr çıxışından maskalanmalıdır! Alınan: {}",
        err_out.2
    );
    assert!(err_out.2.contains("******"));

    // 3. Müvəqqəti açar və known_hosts qalıqları olmamalıdır
    let after_keys = count_temp_files_with_prefix(&["temp_ssh_key_", "md_known_hosts_"]);
    assert!(
        after_keys <= before_keys,
        "Müvəqqəti açar/known_hosts faylları qalmamalıdır! Before={}, After={}",
        before_keys,
        after_keys
    );
    // RAII TempKeyGuard ilə yaradılmış birbaşa qoruma da silinməlidir
    let guard_path = {
        let g = ssh::write_temp_ssh_key_async("b2_guard_check", "-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----").await.unwrap();
        let p = g.path().to_string();
        assert!(Path::new(&p).exists(), "Guard aktiv ikən açar faylı mövcud olmalıdır");
        drop(g);
        p
    };
    assert!(!Path::new(&guard_path).exists(), "Guard drop olduqda açar faylı dərhal silinməlidir");

    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b2_legacy_server_migration_keeps_remote_and_loopback_unverified() {
    let _guard = env_lock().lock().await;
    let dir = std::env::temp_dir().join(format!("md_pbb2_legacy_mig_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("legacy.db");

    // 1. Köhnə sxemə uyğun cədvəli əl ilə qururuq (host_key_* sütunları olmadan!)
    {
        let opts = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true);
        let raw_pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
        sqlx::query(
            "CREATE TABLE servers (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                ip TEXT NOT NULL UNIQUE,
                ssh_user TEXT NOT NULL,
                ssh_key TEXT NOT NULL,
                ssh_key_id TEXT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
            );"
        ).execute(&raw_pool).await.unwrap();

        sqlx::query(
            "CREATE TABLE applications (
                id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, repo_url TEXT NOT NULL,
                branch TEXT NOT NULL, port INTEGER NOT NULL, server_id TEXT NOT NULL,
                status TEXT DEFAULT 'stopped', env_vars TEXT, build_pack_type TEXT DEFAULT 'dockerfile',
                build_command TEXT, run_command TEXT, dockerfile_path TEXT, entrypoint TEXT,
                command TEXT, target TEXT, work_dir TEXT, privileged INTEGER DEFAULT 0,
                memory_limit TEXT, cpu_limit REAL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                updated_at DATETIME DEFAULT CURRENT_TIMESTAMP, last_commit_hash TEXT,
                cf_worker_url TEXT, deploy_type TEXT DEFAULT 'git', registry_image TEXT
            );"
        ).execute(&raw_pool).await.unwrap();

        sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES ('local-server-id', 'Local', 'local', 'local', 'local')").execute(&raw_pool).await.unwrap();
        sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES ('legacy-loop', 'Legacy Loopback', '127.0.0.1', 'root', 'OLDKEY')").execute(&raw_pool).await.unwrap();
        sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES ('legacy-rem', 'Legacy Remote', '192.0.2.50', 'ubuntu', 'OLDKEY2')").execute(&raw_pool).await.unwrap();
    }

    // 2. Real init_db() ilə köhnə bazanı keçiririk
    let migrated_pool = setup_full_test_db(&db_path).await;

    let st_local: String = sqlx::query_scalar("SELECT host_key_status FROM servers WHERE id = 'local-server-id'")
        .fetch_one(&migrated_pool).await.unwrap();
    let st_loop: String = sqlx::query_scalar("SELECT host_key_status FROM servers WHERE id = 'legacy-loop'")
        .fetch_one(&migrated_pool).await.unwrap();
    let st_rem: String = sqlx::query_scalar("SELECT host_key_status FROM servers WHERE id = 'legacy-rem'")
        .fetch_one(&migrated_pool).await.unwrap();

    assert_eq!(st_local, "local", "ip='local' serveri 'local' olmalıdır");
    assert_eq!(st_loop, "unverified", "Köhnə 127.0.0.1 serveri 'unverified' olmalıdır (local və ya trusted olmamalıdır!)");
    assert_eq!(st_rem, "unverified", "Köhnə uzaq server 'unverified' olmalıdır");

    drop(migrated_pool);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_b2_stream_timeout_cancel_and_local_execution_real_router() {
    let (pool, dir, _) = setup_isolated_db().await;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS applications (
            id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, repo_url TEXT NOT NULL,
            branch TEXT NOT NULL, port INTEGER NOT NULL, server_id TEXT NOT NULL,
            status TEXT DEFAULT 'stopped', env_vars TEXT, build_pack_type TEXT DEFAULT 'dockerfile',
            build_command TEXT, run_command TEXT, dockerfile_path TEXT, entrypoint TEXT,
            command TEXT, target TEXT, work_dir TEXT, privileged INTEGER DEFAULT 0,
            memory_limit TEXT, cpu_limit REAL, created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP, last_commit_hash TEXT,
            tunnel_id TEXT, cloudflare_url TEXT, backup_cloudflare_url TEXT, backup_tunnel_id TEXT,
            cf_worker_url TEXT, deploy_type TEXT DEFAULT 'git', registry_image TEXT,
            auto_deploy_enabled INTEGER DEFAULT 0, auto_deploy_interval INTEGER DEFAULT 15,
            auto_deploy_timeout INTEGER DEFAULT 10, last_auto_deploy_check DATETIME,
            current_deployment_id TEXT, deploy_generation INTEGER DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS deployments (
            id TEXT PRIMARY KEY, application_id TEXT NOT NULL, status TEXT NOT NULL,
            logs TEXT DEFAULT '', created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            finished_at DATETIME
        );"
    )
    .execute(&pool)
    .await
    .unwrap();

    // 1. Streaming timeout testi (səssiz proses dayandırılıb wait olunmalıdır)
    let bat_sleep = "@echo off\npowershell.exe -NoProfile -NonInteractive -Command \"Start-Sleep -Seconds 20\" >nul 2>&1\nexit /b 0\n";
    let sh_sleep = "#!/bin/sh\nsleep 20\nexit 0\n";
    let fake_sleep = write_fake_script(&dir, "fake_stream_sleep", bat_sleep, sh_sleep);

    let (_alg, fp, norm_pub) = ssh::compute_openssh_sha256_fingerprint(PUB_KEY_A).unwrap();
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_algorithm, host_key_fingerprint, host_key_public) VALUES ('srv-st', 'StreamSrv', '198.51.100.40', 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----', 'trusted', 'ssh-ed25519', ?, ?)"
    )
    .bind(&fp)
    .bind(&norm_pub)
    .execute(&pool)
    .await
    .unwrap();

    let srv_st = sqlx::query_as::<_, Server>("SELECT * FROM servers WHERE id = 'srv-st'")
        .fetch_one(&pool)
        .await
        .unwrap();

    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES ('app-st', 'app-st', 'https://example.com/a.git', 'main', 9090, 'srv-st', 'stopped')")
        .execute(&pool)
        .await
        .unwrap();
    let dep_st = format!("dep-st-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, 'app-st', 'building', '')")
        .bind(&dep_st)
        .execute(&pool)
        .await
        .unwrap();

    let key_guard = ssh::write_temp_ssh_key_async("b2_st", "-----BEGIN OPENSSH PRIVATE KEY-----\nTEST\n-----END OPENSSH PRIVATE KEY-----")
        .await
        .unwrap();
    let exec_timeout = RealCommandExecutor::with_ssh_binary_strict_timeout(
        fake_sleep.to_string_lossy().into_owned(),
        Duration::from_millis(600),
    );
    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let start = std::time::Instant::now();
    let st_res = exec_timeout
        .run_ssh_stream(&srv_st, key_guard.path(), "sleep_forever", logs.clone(), &dep_st, Some(pool.clone()))
        .await;
    assert!(st_res.is_err(), "Streaming timeout Err qaytarmalıdır: {:?}", st_res);
    assert!(start.elapsed() < Duration::from_secs(5), "Stream timeout sürətlə bitməlidir");

    let db_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_st)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(db_logs.contains("zaman aşımına düşdü"), "DB logunda timeout mesajı olmalıdır: {}", db_logs);

    // 2. Lokal streaming icrası (server.ip == "local" — ssh_binary səhv belə olsa çağırılmır!)
    let local_srv = Server {
        id: "local-server-id".to_string(),
        name: "Local Host".to_string(),
        ip: "local".to_string(),
        ssh_user: "local".to_string(),
        ssh_key: "local".to_string(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };
    let dep_loc = format!("dep-loc-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, 'app-st', 'building', '')")
        .bind(&dep_loc)
        .execute(&pool)
        .await
        .unwrap();

    let exec_bad_ssh = RealCommandExecutor::with_ssh_binary_strict("NON_EXISTENT_SSH_BINARY_SHOULD_NOT_RUN".to_string());
    let loc_logs = Arc::new(tokio::sync::Mutex::new(String::new()));
    let loc_res = exec_bad_ssh
        .run_ssh_stream(&local_srv, "", "echo LOCAL_STREAM_PASS", loc_logs.clone(), &dep_loc, Some(pool.clone()))
        .await;
    assert_eq!(loc_res.unwrap(), true, "local stream SSH çağırmadan uğurlu olmalıdır");
    let loc_log_text = loc_logs.lock().await.clone();
    assert!(loc_log_text.contains("LOCAL_STREAM_PASS"), "Lokal stream çıxışı loqda görünməlidir: {}", loc_log_text);

    drop(key_guard);
    drop(pool);
    let _ = std::fs::remove_dir_all(&dir);
}
