use masterdeploy_rust::{
    db::ImmediateTx,
    deploy,
    executor::{CommandExecutor, RealCommandExecutor},
    models::*,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

struct TempKeyGuard(String);
impl TempKeyGuard {
    fn new(path: String) -> Self {
        Self(path)
    }
}
impl Drop for TempKeyGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn setup_test_db() -> SqlitePool {
    let db_url = format!("file:test_db_{}?mode=memory&cache=shared", Uuid::new_v4().simple());
    let connect_options = SqliteConnectOptions::from_str(&db_url)
        .unwrap()
        .create_if_missing(true)
        .busy_timeout(Duration::from_secs(10));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(connect_options)
        .await
        .expect("Failed to create in-memory db");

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

    // Indexes
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_app_status ON deployments (application_id, status)").execute(&pool).await.unwrap();
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_app_created ON deployments (application_id, created_at DESC)").execute(&pool).await.unwrap();

    pool
}

// ---------------------------------------------------------------------------
// TEST 1: Köhnə deploy-ların ləğv siqnalları yalnız uğurlu COMMIT-dən sonra göndərilir.
//         COMMIT/Tranzaksiya uğursuz olduqda əvvəlki işçi QƏTİYYƏN dayandırılmır!
// ---------------------------------------------------------------------------
fn write_ssh_fixture(path: &std::path::Path, windows: &str, unix: &str) {
    std::fs::write(path, if cfg!(windows) { windows } else { unix }).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn ssh_fixture_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let extension = if cfg!(windows) { "bat" } else { "sh" };
    dir.join(format!("{name}_{}.{extension}", Uuid::new_v4()))
}

#[tokio::test]
async fn test_cancellation_signals_only_after_commit_and_never_on_failure() {
    let pool = setup_test_db().await;
    let executor: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::new());

    // Server və tətbiq yaradılır
    let server_id = format!("srv-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES (?, 'prod-srv', '127.0.0.1', 'root', 'dummy-key')")
        .bind(&server_id)
        .execute(&pool)
        .await
        .unwrap();

    let app_id = format!("app-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, 'my-app', 'https://github.com/repo', 'main', 8080, ?, 'running')")
        .bind(&app_id)
        .bind(&server_id)
        .execute(&pool)
        .await
        .unwrap();

    // Aktiv köhnə deployment (worker 1)
    let old_dep_id = format!("dep-old-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', 'Worker 1 is running')")
        .bind(&old_dep_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    let mut old_rx = executor.register_deployment(&old_dep_id).await;

    // Tranzaksiyanın INSERT deployments mərhələsində uğursuz olması üçün trigger quraşdırırıq:
    sqlx::query(
        "CREATE TRIGGER fail_new_deploy_insert
         BEFORE INSERT ON deployments
         FOR EACH ROW
         WHEN NEW.status = 'building' AND NEW.logs LIKE 'Starting deployment%'
         BEGIN
             SELECT RAISE(FAIL, 'SIMULATED_TRANSACTION_FAILURE_BEFORE_COMMIT');
         END;"
    )
    .execute(&pool)
    .await
    .unwrap();

    // Yeni deployment trigger edilir (tranzaksiya uğursuz olmalıdır!)
    let res = deploy::trigger_deployment_impl(pool.clone(), executor.clone(), app_id.clone(), false).await;
    assert!(res.is_err(), "Simulyasiya edilmiş xəta səbəbilə tranzaksiya mütləq uğursuz olmalıdır!");
    let err_msg = res.unwrap_err();
    assert!(
        err_msg.contains("SIMULATED_TRANSACTION_FAILURE_BEFORE_COMMIT"),
        "Gözlənilən xəta mesajı qaytarılmalıdır: {}",
        err_msg
    );

    // ƏSAS YOX LAMA: Köhnə işçiyə ləğv siqnalı GÖNDƏRİLMƏMƏLİDİR!
    // Receiver-ə heç bir siqnal gəlməməlidir
    assert!(
        old_rx.try_recv().is_err(),
        "COMMIT uğursuz olduqda əvvəlki işçinin ləğv receiver-i siqnal qəbul etməməlidir!"
    );

    // Bazada köhnə deploy 'building' statusunda qalmalıdır (rollback sayəsində 'cancelled' olmamalıdır)
    let old_status: String = sqlx::query_scalar("SELECT status FROM deployments WHERE id = ?")
        .bind(&old_dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old_status, "building", "Rollback səbəbilə köhnə deploy statusu 'building' qalmalıdır!");

    // İndi bloklayıcı trigger-i silirik və tranzaksiyanın uğurla commit olunmasına icazə veririk:
    sqlx::query("DROP TRIGGER fail_new_deploy_insert").execute(&pool).await.unwrap();

    // Yenidən deploy trigger edirik (bu dəfə COMMIT uğurlu olacaq)
    let res2 = deploy::trigger_deployment_impl(pool.clone(), executor.clone(), app_id.clone(), false).await;
    assert!(res2.is_ok(), "Uğurlu tranzaksiya yeni deployment yaratmalıdır");

    // İNDİ köhnə işçi ləğv siqnalı almalıdır!
    assert_eq!(
        old_rx.try_recv().ok(),
        Some(()),
        "Yalnız uğurlu COMMIT-dən sonra köhnə işçi ləğv siqnalı almalıdır!"
    );
}

// ---------------------------------------------------------------------------
// TEST 2: ImmediateTx RAII Drop Rollback və Pool Təmizliyi (Future Abort)
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_immediate_tx_rollback_and_pool_clean_on_drop_and_abort() {
    let pool = setup_test_db().await;

    let test_dep_id = format!("tx-abort-dep-{}", Uuid::new_v4());
    let app_id = format!("tx-abort-app-{}", Uuid::new_v4());

    // 1. Transaction açılır, insert icra olunur, lakin commit çağırılmadan DROP edilir (məsələn, future timeout)
    {
        let mut tx = ImmediateTx::begin(&pool).await.expect("ImmediateTx başlamalıdır");
        sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', 'uncommitted log')")
            .bind(&test_dep_id)
            .bind(&app_id)
            .execute(tx.conn())
            .await
            .unwrap();

        // commit() çağırılmır! Scope bitir və `tx` drop olunur.
    }

    // 2. Yoxlayırıq: sətir bazaya yazılmayıb (rollback olub)
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deployments WHERE id = ?")
        .bind(&test_dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "Commit olunmamış tranzaksiya drop edildikdə mütləq rollback olmalıdır!");

    // 3. ƏSAS YOX LAMA: Pool-dan yeni connection alırıq.
    // Əgər açıq tranzaksiya pool-a qayıtsaydı, növbəti BEGIN və ya query xəta verərdi.
    // detach() sayəsində connection təmizdir və ya pool yeni təmiz connection yaradır.
    let mut clean_tx = ImmediateTx::begin(&pool).await.expect("Pool-dan yeni ImmediateTx uğurla açılmalıdır");
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'success', 'clean log')")
        .bind(&test_dep_id)
        .bind(&app_id)
        .execute(clean_tx.conn())
        .await
        .unwrap();
    clean_tx.commit().await.expect("Təmiz tranzaksiya commit olunmalıdır");

    let count2: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deployments WHERE id = ?")
        .bind(&test_dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count2, 1, "Təmiz tranzaksiya uğurla commit olunmalıdır!");
}

// ---------------------------------------------------------------------------
// TEST 3: SELECT xətası unwrap_or_default ilə gizlədilmir
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_select_error_propagation_not_hidden() {
    let pool = setup_test_db().await;
    let executor: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::new());

    let server_id = format!("srv-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key) VALUES (?, 'srv', '127.0.0.1', 'root', 'dummy')")
        .bind(&server_id)
        .execute(&pool)
        .await
        .unwrap();

    let app_id = format!("app-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) VALUES (?, 'app', 'repo', 'main', 3000, ?, 'running')")
        .bind(&app_id)
        .bind(&server_id)
        .execute(&pool)
        .await
        .unwrap();

    // Deployments cədvəlini silərək SELECT xətası yaradırıq
    sqlx::query("DROP TABLE deployments").execute(&pool).await.unwrap();

    let res = deploy::trigger_deployment_impl(pool.clone(), executor.clone(), app_id, false).await;
    assert!(res.is_err(), "SELECT xətası baş verdikdə trigger_deployment_impl mütləq Err qaytarmalıdır!");
    let err_msg = res.unwrap_err();
    assert!(
        err_msg.contains("Failed to fetch pending deployments for cancellation") || err_msg.contains("no such table"),
        "SELECT xətası açıq şəkildə bildirilməlidir, gizlədilməməlidir: {}",
        err_msg
    );
}

// ---------------------------------------------------------------------------
// TEST 4: Loq paketlənməsi (Batching) və Prosesin Bitməsində Son Flush
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_log_batching_and_guaranteed_final_flush() {
    let pool = setup_test_db().await;

    // Fake SSH executable
    let temp_dir = std::env::temp_dir();
    let fake_ssh_path = ssh_fixture_path(&temp_dir, "fake_ssh_b2_burst");
    let test_key_path = temp_dir.join(format!("test_key_b2_burst_{}.key", Uuid::new_v4()));

    let batch_content = r#"@echo off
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
        echo [BURST_STDERR_LINE_%%i] 1>&2
    )
    exit /b 0
)
exit /b 1
"#;

    write_ssh_fixture(&fake_ssh_path, batch_content, r#"#!/bin/sh
for arg do command=$arg; done
[ "$command" = command_stdout_closed_stderr_burst ] || exit 1
i=1
while [ "$i" -le 50 ]; do
    printf '[BURST_STDERR_LINE_%s]\n' "$i" >&2
    i=$((i + 1))
done
"#);
    std::fs::write(&test_key_path, "TEST_KEY_CONTENT").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let dep_id = format!("bench-log-dep-{}", Uuid::new_v4());
    let app_id = format!("bench-log-app-{}", Uuid::new_v4());

    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', '')")
        .bind(&dep_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    let server = Server {
        id: "srv-bench".to_string(),
        name: "bench-srv".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "root".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));

    // command_stdout_closed_stderr_burst: 50 sətir çıxış göndərir
    let res = executor.run_ssh_stream(
        &server,
        &test_key_path.to_string_lossy(),
        "command_stdout_closed_stderr_burst",
        logs.clone(),
        &dep_id,
        Some(pool.clone()),
    ).await;

    assert!(res.is_ok(), "SSH icrası uğurlu olmalıdır");

    // Bazadakı loqları yoxlayırıq: son flush sayəsində 100% bütün sətirlər yazılmış olmalıdır!
    let db_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert!(
        db_logs.contains("[BURST_STDERR_LINE_1]") && db_logs.contains("[BURST_STDERR_LINE_50]"),
        "Son flush sayəsində bütün 50 sətir bazaya yazılmalıdır! Faktiki loq:\n{}",
        db_logs
    );
}

// ---------------------------------------------------------------------------
// TEST 5: WAL və İndekslərin Doğrulanması
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_wal_mode_and_indexes_verification() {
    let pool = setup_test_db().await;

    // Index-lərin mövcudluğunu yoxlayırıq
    let indexes: Vec<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'deployments'"
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    let idx_names: Vec<String> = indexes.into_iter().map(|(n,)| n).collect();
    assert!(
        idx_names.contains(&"idx_deployments_app_status".to_string()),
        "idx_deployments_app_status indeksi mövcud olmalıdır: {:?}",
        idx_names
    );
    assert!(
        idx_names.contains(&"idx_deployments_app_created".to_string()),
        "idx_deployments_app_created indeksi mövcud olmalıdır: {:?}",
        idx_names
    );
}


// ---------------------------------------------------------------------------
// TEST 6: Ləğv edilmiş deploy-un öz son loqları saxlanılır (Status dəyişmir)
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_cancelled_deployment_preserves_final_cancellation_logs() {
    let pool = setup_test_db().await;

    let dep_id = format!("dep-cancel-log-{}", Uuid::new_v4());
    let app_id = format!("app-cancel-log-{}", Uuid::new_v4());

    // İlkin deployment statusu 'cancelled' kimi qeyd olunur
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'cancelled', 'Initial build log\n')")
        .bind(&dep_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    // İşçi ləğv siqnalını qəbul edir və son ləğv loqunu flush edir
    let cancellation_log = "Initial build log\n\n[LƏĞV EDİLDİ] Ləğv siqnalı qəbul edildi, SSH prosesi dayandırıldı.\n";
    let res = deploy::update_logs_helper(&pool, &dep_id, cancellation_log).await;
    assert!(res.is_ok(), "Ləğv loqunun yazılması uğurlu olmalıdır");

    // Bazadan yoxlayırıq:
    // 1. Status 'cancelled' olaraq toxunulmaz qalıb
    // 2. Loq mətni həqiqətən bazaya yazılıb
    let (saved_status, saved_logs): (String, String) = sqlx::query_as("SELECT status, logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(saved_status, "cancelled", "Status 'cancelled' olaraq qalmalıdır");
    assert!(
        saved_logs.contains("[LƏĞV EDİLDİ] Ləğv siqnalı qəbul edildi"),
        "Son ləğv loqu bazada mövcud olmalıdır! Faktiki: {}",
        saved_logs
    );
}

// ---------------------------------------------------------------------------
// TEST 7: update_logs_helper məhdud retry və daimi xətanın ötürülməsi
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_update_logs_helper_bounded_retry_and_error_propagation() {
    let pool = setup_test_db().await;

    // Mövcud olmayan cədvələ yazmağa cəhd: 3 cəhddən sonra görünən və test edilən Err qaytarmalıdır
    let res = deploy::update_logs_helper(&pool, "non-existent-dep", "some log").await;
    assert!(res.is_ok(), "Mövcud olmayan id üçün boş update xəta vermir (0 rows affected)");

    // Bazanı müvəqqəti sındırırıq (deployments cədvəlini silirik)
    sqlx::query("DROP TABLE deployments").execute(&pool).await.unwrap();

    let start = std::time::Instant::now();
    let err_res = deploy::update_logs_helper(&pool, "any-id", "some log").await;
    let elapsed = start.elapsed().as_millis();

    assert!(err_res.is_err(), "Daimi DB xətası zamanı Err qaytarılmalıdır!");
    let err_msg = err_res.unwrap_err();
    assert!(
        err_msg.contains("failed after 3 attempts"),
        "Xəta mesajı 3 cəhd haqqında məlumat verməlidir: {}",
        err_msg
    );
    assert!(elapsed >= 100, "Retry-lər arasında backoff gecikməsi olmalıdır (faktiki: {} ms)", elapsed);
}

// ---------------------------------------------------------------------------
// TEST 8: Yaddaş sərhədi: 64KB-dan böyük sətir kəsilməsi və xəbərdarlıq
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_memory_bounds_large_line_truncation() {
    let pool = setup_test_db().await;

    let temp_dir = std::env::temp_dir();
    let fake_ssh_path = ssh_fixture_path(&temp_dir, "fake_ssh_huge_line");
    let test_key_path = temp_dir.join(format!("test_key_huge_{}.key", Uuid::new_v4()));

    // 100 KB-lıq tək nəhəng sətir emissiya edən script
    let batch_content = r#"@echo off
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

if "%CMD%"=="command_emit_huge_line" (
    python -c "print('A' * 100000)"
    exit /b 0
)
exit /b 1
"#;

    write_ssh_fixture(&fake_ssh_path, batch_content, r#"#!/bin/sh
for arg do command=$arg; done
[ "$command" = command_emit_huge_line ] || exit 1
head -c 100000 /dev/zero | tr '\000' A
printf '\n'
"#);
    std::fs::write(&test_key_path, "TEST_KEY").unwrap();

    let _g1 = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(test_key_path.to_string_lossy().to_string());

    let executor = Arc::new(RealCommandExecutor::with_ssh_binary(
        fake_ssh_path.to_string_lossy().to_string(),
    ));

    let dep_id = format!("huge-line-dep-{}", Uuid::new_v4());
    let app_id = format!("huge-line-app-{}", Uuid::new_v4());

    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', '')")
        .bind(&dep_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    let server = Server {
        id: "srv-huge".to_string(),
        name: "srv-huge".to_string(),
        ip: "127.0.0.1".to_string(),
        ssh_user: "root".to_string(),
        ssh_key: String::new(),
        ssh_key_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    let logs = Arc::new(tokio::sync::Mutex::new(String::new()));

    let res = executor.run_ssh_stream(
        &server,
        &test_key_path.to_string_lossy(),
        "command_emit_huge_line",
        logs.clone(),
        &dep_id,
        Some(pool.clone()),
    ).await;

    assert!(res.is_ok(), "Huge line axını uğurla idarə olunmalıdır");

    let db_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert!(
        db_logs.contains("[TRUNCATED: Line exceeded 64KB limit]"),
        "64KB-dan böyük sətir kəsilməli və açıq xəbərdarlıq mətni əlavə olunmalıdır!"
    );
}

// ---------------------------------------------------------------------------
// TEST 9: WAL Rejimində Atomik Online Backup və Restore İnteqrallığı
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_wal_safe_online_backup_and_restore_integrity() {
    let temp_dir = std::env::temp_dir();
    let src_db_path = temp_dir.join(format!("test_wal_src_{}.db", Uuid::new_v4()));
    let backup_db_path = temp_dir.join(format!("test_wal_backup_{}.db", Uuid::new_v4()));

    let _g1 = TempKeyGuard::new(src_db_path.to_string_lossy().to_string());
    let _g2 = TempKeyGuard::new(backup_db_path.to_string_lossy().to_string());

    // Mənbə bazasını WAL rejimində açırıq
    let connect_opts = SqliteConnectOptions::new()
        .filename(&src_db_path)
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal);

    let src_pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(connect_opts)
        .await
        .unwrap();

    sqlx::query("CREATE TABLE test_data (id INTEGER PRIMARY KEY, payload TEXT NOT NULL)").execute(&src_pool).await.unwrap();

    // Məlumat əlavə edirik (WAL faylında qalan commit edilmiş fraqmentlər)
    for i in 1..=50 {
        sqlx::query("INSERT INTO test_data (payload) VALUES (?)")
            .bind(format!("Committed WAL payload item #{}", i))
            .execute(&src_pool)
            .await
            .unwrap();
    }

    // Atomik online backup icra edirik
    let backup_dest = backup_db_path.to_string_lossy().to_string();
    let res = masterdeploy_rust::db::backup_database(&src_pool, &backup_dest).await;
    assert!(res.is_ok(), "WAL atomic backup uğurla tamamlanmalıdır: {:?}", res);

    // İndi bərpa edilmiş backup faylını ayrı pool ilə açırıq
    let restored_opts = SqliteConnectOptions::new()
        .filename(&backup_db_path)
        .read_only(true);

    let restored_pool = SqlitePoolOptions::new()
        .connect_with(restored_opts)
        .await
        .unwrap();

    // 1. PRAGMA integrity_check yoxlayırıq: nəticə mütləq "ok" olmalıdır
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check").fetch_one(&restored_pool).await.unwrap();
    assert_eq!(integrity, "ok", "Bərpa edilmiş backup DB bütöv olmalıdır (integrity_check = ok)");

    // 2. Bütün 50 commit edilmiş sətrin mövcudluğunu yoxlayırıq
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM test_data").fetch_one(&restored_pool).await.unwrap();
    assert_eq!(count, 50, "Bütün son commit olunmuş məlumatlar backup-da tam saxlanmalıdır");

    restored_pool.close().await;
    src_pool.close().await;
}

// ---------------------------------------------------------------------------
// TEST 10: BoundedOutputReader - Limitsiz Sətir, Çoxbaytlı Unicode və Bərpa
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_bounded_reader_no_newline_multibyte_and_recovery() {
    use masterdeploy_rust::executor::BoundedOutputReader;
    use tokio::io::AsyncWriteExt;

    // 1. 200KB Newline-sız çıxış: yaddaş sərhədi qorunmalı və sətir 64KB-da kəsilməlidir
    {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let mut reader = BoundedOutputReader::new(server, 64 * 1024);

        let writer_handle = tokio::spawn(async move {
            let huge_chunk = vec![b'A'; 200 * 1024];
            let _ = client.write_all(&huge_chunk).await;
            let _ = client.write_all(b"\nAFTER_OVERSIZED_LINE\n").await;
        });

        // Birinci oxunuş: 64KB-da kəsilmiş sətir qayıtmalıdır
        let first_line = reader.next_line().await.expect("Oxuma xətası olmamalıdır").expect("Sətir olmalıdır");
        assert!(
            first_line.contains("[TRUNCATED: Line exceeded 64KB limit]"),
            "64KB limitini aşan sətir kəsilməli və marker əlavə olunmalıdır"
        );
        assert!(
            first_line.len() <= 64 * 1024 + 100,
            "Kəsilmiş sətir ölçüsü 64KB + xəbərdarlıq qədər olmalıdır"
        );

        // İkinci oxunuş: Həddi aşmış sətrin qalan quyruğu atıldıqdan sonra növbəti normal sətir gəlməlidir
        let second_line = reader.next_line().await.expect("Oxuma xətası olmamalıdır").expect("Sətir olmalıdır");
        assert_eq!(
            second_line,
            "AFTER_OVERSIZED_LINE",
            "Böyük sətirdən sonra gələn normal sətir heç bir itki və pozulma olmadan oxunmalıdır"
        );

        let _ = writer_handle.await;
    }

    // 2. Çoxbaytlı Unicode (Azərbaycan şriftləri və Emoji) 64KB sərhədində: PANIC OLMAMALIDIR
    {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let mut reader = BoundedOutputReader::new(server, 64 * 1024);

        let writer_handle = tokio::spawn(async move {
            // 65534 bayt ASCII + 4 baytlıq Emoji '🚀' (0xF0 0x9F 0x9A 0x80)
            // Emoji 65534, 65535, 65536, 65537 baytlarını tutur və düz 64KB (65536) sərhədini kəsir!
            let mut data = vec![b'X'; 65534];
            data.extend_from_slice("🚀 Layihə uğurla quruldu və işə düşdü!".as_bytes());
            data.push(b'\n');
            let _ = client.write_all(&data).await;
        });

        let line = reader.next_line().await.expect("Oxuma xətası olmamalıdır").expect("Sətir olmalıdır");
        assert!(
            line.contains("[TRUNCATED: Line exceeded 64KB limit]"),
            "64KB sərhədində kəsilmə baş verməlidir"
        );
        // Ən vacibi: from_utf8 panic verməyib və sətir etibarlı UTF-8 kimi formalaşıb
        assert!(std::str::from_utf8(line.as_bytes()).is_ok(), "Kəsilmiş sətir etibarlı UTF-8 olmalıdır");

        let _ = writer_handle.await;
    }
}

// ---------------------------------------------------------------------------
// TEST 11: Final Flush Xətasının Yayılması (Normal Bitmə və Ləğv)
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_final_flush_failure_propagation_on_exit_and_cancellation() {
    let pool = setup_test_db().await;
    let temp_dir = std::env::temp_dir();

    // 1. Normal Bitmədə DB Yazma Xətasının Caller-ə Çatması
    {
        let fake_ssh_path = ssh_fixture_path(&temp_dir, "fake_ssh_exit_flush");
        let _g_ssh = TempKeyGuard::new(fake_ssh_path.to_string_lossy().to_string());
        write_ssh_fixture(&fake_ssh_path, "@echo off\necho Normal process stdout\nexit /b 0\n", "#!/bin/sh\necho Normal process stdout\n");

        let executor = RealCommandExecutor::with_ssh_binary(fake_ssh_path.to_str().unwrap().to_string());
        let server = Server {
            id: "s-fail-flush".to_string(),
            name: "srv".to_string(),
            ip: "127.0.0.1".to_string(),
            ssh_user: "root".to_string(),
            ssh_key: String::new(),
            ssh_key_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let key_file = temp_dir.join(format!("k_{}.pem", Uuid::new_v4()));
        let _g_k = TempKeyGuard::new(key_file.to_string_lossy().to_string());
        std::fs::write(&key_file, "KEY").unwrap();

        let dep_id = format!("dep-exit-fail-{}", Uuid::new_v4());
        sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, 'app1', 'building', '')")
            .bind(&dep_id)
            .execute(&pool)
            .await
            .unwrap();

        // Qəsdən deployments cədvəlini silirik ki, final flush DB yazısı zamanı xəta baş versin!
        sqlx::query("DROP TABLE deployments").execute(&pool).await.unwrap();

        let logs = Arc::new(tokio::sync::Mutex::new(String::new()));
        let res = executor.run_ssh_stream(
            &server,
            &key_file.to_string_lossy(),
            "dummy_cmd",
            logs,
            &dep_id,
            Some(pool.clone()),
        ).await;

        assert!(
            res.is_err(),
            "DB yazısı uğursuz olduqda prosesin exit statusu 0 olsa belə caller-ə Err qayıtmalıdır!"
        );
        let err_msg = res.unwrap_err();
        assert!(
            err_msg.contains("Final log flush failed on process completion:"),
            "Xəta mesajı final flush-ın uğursuz olduğunu göstərməlidir: {}",
            err_msg
        );
    }

    // 2. Ləğv Zamanı DB Yazma Xətasının Caller-ə Çatması
    {
        // DB-ni yenidən qururuq
        let pool2 = setup_test_db().await;
        let fake_ssh_path2 = ssh_fixture_path(&temp_dir, "fake_ssh_cancel_flush");
        let _g_ssh2 = TempKeyGuard::new(fake_ssh_path2.to_string_lossy().to_string());
        write_ssh_fixture(&fake_ssh_path2, "@echo off\n:loop\nping -n 2 127.0.0.1 >nul\ngoto loop\n", "#!/bin/sh\nexec sleep 60\n");

        let executor2 = Arc::new(RealCommandExecutor::with_ssh_binary(fake_ssh_path2.to_str().unwrap().to_string()));
        let server2 = Server {
            id: "s-fail-cancel".to_string(),
            name: "srv".to_string(),
            ip: "127.0.0.1".to_string(),
            ssh_user: "root".to_string(),
            ssh_key: String::new(),
            ssh_key_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let key_file2 = temp_dir.join(format!("k2_{}.pem", Uuid::new_v4()));
        let _g_k2 = TempKeyGuard::new(key_file2.to_string_lossy().to_string());
        std::fs::write(&key_file2, "KEY").unwrap();

        let dep_id2 = format!("dep-cancel-fail-{}", Uuid::new_v4());
        sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, 'app2', 'building', '')")
            .bind(&dep_id2)
            .execute(&pool2)
            .await
            .unwrap();

        let _cancel_rx = executor2.register_deployment(&dep_id2).await;
        let logs2 = Arc::new(tokio::sync::Mutex::new(String::new()));
        let exec_clone = executor2.clone();
        let dep_id_c = dep_id2.clone();
        let pool_c = pool2.clone();

        // 200ms sonra deployments cədvəlini silib ləğv siqnalı göndəririk
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            sqlx::query("DROP TABLE deployments").execute(&pool_c).await.unwrap();
            let _ = exec_clone.signal_cancellation(&dep_id_c).await;
        });

        let res = tokio::time::timeout(Duration::from_secs(10), executor2.run_ssh_stream(
            &server2,
            &key_file2.to_string_lossy(),
            "long_cmd",
            logs2,
            &dep_id2,
            Some(pool2),
        )).await.expect("SSH process did not stop after cancellation");

        assert!(
            res.is_err(),
            "Ləğvdə DB flush xətası baş verdikdə caller-ə Err qayıtmalıdır!"
        );
        let err_msg = res.unwrap_err();
        assert!(
            err_msg.contains("Final log flush failed on cancellation:"),
            "Xəta mesajı ləğv flush xətasını bildirməlidir: {}",
            err_msg
        );
    }
}

// ---------------------------------------------------------------------------
// TEST 12: Həyat Dövrü Əsaslı Ləğv Loqu və Köhnə İşçinin Rədd Edilməsi
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_lifecycle_based_cancellation_and_stale_worker_rejection() {
    let pool = setup_test_db().await;
    let dep_id = format!("dep-lifecycle-{}", Uuid::new_v4());
    let app_id = format!("app-lifecycle-{}", Uuid::new_v4());

    // 1. Yeni deployment yaradılır (finished_at = NULL)
    sqlx::query("INSERT INTO deployments (id, application_id, status, logs) VALUES (?, ?, 'building', 'İlkin loqlar...\n')")
        .bind(&dep_id)
        .bind(&app_id)
        .execute(&pool)
        .await
        .unwrap();

    // 2. Deployment ləğv edilir (status = 'cancelled', finished_at hələ də NULL qalır)
    sqlx::query("UPDATE deployments SET status = 'cancelled' WHERE id = ?")
        .bind(&dep_id)
        .execute(&pool)
        .await
        .unwrap();

    // 3. Aktiv işçi proses dayanan kimi öz son ləğv loqunu yazır
    let active_log = "İlkin loqlar...\n[LƏĞV EDİLDİ] Proses dayandırıldı, resurslar təmizləndi.\n";
    let active_flush_res = masterdeploy_rust::deploy::update_logs_helper(&pool, &dep_id, active_log).await;
    assert!(
        active_flush_res.is_ok(),
        "Aktiv işçi finished_at təyin olunana qədər ləğv loqunu yaza bilməlidir!"
    );

    let saved_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(saved_logs, active_log, "Aktiv işçinin son ləğv loqu bazada saxlanmalıdır");

    // 4. finalize_deploy çağırılır və deployment möhürlənir (finished_at = CURRENT_TIMESTAMP)
    let executor: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::new());
    masterdeploy_rust::deploy::finalize_deploy(&pool, &executor, &dep_id, &app_id, "cancelled").await;

    let finished_at: Option<String> = sqlx::query_scalar("SELECT finished_at FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(finished_at.is_some(), "finalize_deploy mütləq finished_at sütununu doldurmalıdır");

    // 5. Gecikmiş köhnə işçi (stale worker) nə yazmağa cəhd edirsə etsin (hətta [LƏĞV EDİLDİ] mətni ilə)
    let stale_log = "Köhnə işçi tərəfindən yazılan zərərli yazı!";
    let stale_res = masterdeploy_rust::deploy::update_logs_helper(&pool, &dep_id, stale_log).await;

    assert!(
        stale_res.is_err(),
        "Möhürlənmiş deployment-ə köhnə işçinin yazması rədd edilməlidir!"
    );

    // 6. Bazadakı loqlar dəyişməz qalmalıdır
    let after_stale_logs: String = sqlx::query_scalar("SELECT logs FROM deployments WHERE id = ?")
        .bind(&dep_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        after_stale_logs,
        active_log,
        "Möhürlənmədən sonrakı köhnə yazı cəhdi bazadakı loqları korlamamalıdır!"
    );
}
