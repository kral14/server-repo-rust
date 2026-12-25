use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;
use uuid::Uuid;

async fn setup_watcher_test_db() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .expect("In-memory SQLite pool yaradılmadı");

    sqlx::query(
        "CREATE TABLE settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE applications (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            repo_url TEXT NOT NULL DEFAULT '',
            branch TEXT NOT NULL DEFAULT 'main',
            port INTEGER NOT NULL DEFAULT 8080,
            server_id TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'running',
            auto_deploy_enabled INTEGER DEFAULT 0,
            auto_deploy_interval INTEGER DEFAULT 15,
            auto_deploy_timeout INTEGER DEFAULT 10,
            last_auto_deploy_check DATETIME,
            cloudflare_url TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE deployments (
            id TEXT PRIMARY KEY,
            application_id TEXT NOT NULL,
            status TEXT NOT NULL,
            logs TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    pool
}

#[tokio::test]
async fn test_autoclean_old_deployments_retention() {
    let pool = setup_watcher_test_db().await;

    let app_id = Uuid::new_v4().to_string();

    // 1. Ayarlarda təmizlik gününü 30 gün olaraq qeyd edirik
    sqlx::query("INSERT INTO settings (key, value) VALUES ('bg_autoclean_enabled', '1')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO settings (key, value) VALUES ('bg_autoclean_days', '30')")
        .execute(&pool)
        .await
        .unwrap();

    // 2. İki növ deployment əlavə edirik: biri 45 gün əvvəlki (köhnə), biri 5 gün əvvəlki (təzə)
    let old_dep_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO deployments (id, application_id, status, logs, created_at) \
         VALUES (?, ?, 'success', 'old logs', datetime('now', '-45 days'))"
    )
    .bind(&old_dep_id)
    .bind(&app_id)
    .execute(&pool)
    .await
    .unwrap();

    let new_dep_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO deployments (id, application_id, status, logs, created_at) \
         VALUES (?, ?, 'success', 'recent logs', datetime('now', '-5 days'))"
    )
    .bind(&new_dep_id)
    .bind(&app_id)
    .execute(&pool)
    .await
    .unwrap();

    // 3. git_watcher-dəki təmizləmə sorğusunu simulyasiya edirik
    let autoclean_days: i32 = sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = 'bg_autoclean_days'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .parse()
        .unwrap();

    let clean_query = format!("DELETE FROM deployments WHERE created_at < datetime('now', '-{} days')", autoclean_days);
    sqlx::query(&clean_query).execute(&pool).await.unwrap();

    // 4. Nəticələri yoxlayırıq: Köhnə silinməli, yeni qalmalıdır
    let old_exists: Option<String> = sqlx::query_scalar("SELECT id FROM deployments WHERE id = ?")
        .bind(&old_dep_id)
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(old_exists.is_none(), "45 gün əvvəlki köhnə deployment silinməlidir");

    let new_exists: Option<String> = sqlx::query_scalar("SELECT id FROM deployments WHERE id = ?")
        .bind(&new_dep_id)
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(new_exists.is_some(), "5 gün əvvəlki yeni deployment bazada saxlanmalıdır");
}

#[tokio::test]
async fn test_auto_deploy_interval_eligibility_logic() {
    let pool = setup_watcher_test_db().await;

    let app1_id = Uuid::new_v4().to_string();
    let app2_id = Uuid::new_v4().to_string();

    // App 1: 20 dəqiqə əvvəl yoxlanıb, interval 15 dəqiqədir -> İNDİ YOXLAMAĞA UYĞUNDUR
    sqlx::query(
        "INSERT INTO applications (id, name, auto_deploy_enabled, auto_deploy_interval, last_auto_deploy_check) \
         VALUES (?, 'ready-app', 1, 15, datetime('now', '-20 minutes'))"
    )
    .bind(&app1_id)
    .execute(&pool)
    .await
    .unwrap();

    // App 2: 3 dəqiqə əvvəl yoxlanıb, interval 15 dəqiqədir -> HƏLƏ VAXTI ÇATMAMIŞDIR
    sqlx::query(
        "INSERT INTO applications (id, name, auto_deploy_enabled, auto_deploy_interval, last_auto_deploy_check) \
         VALUES (?, 'too-early-app', 1, 15, datetime('now', '-3 minutes'))"
    )
    .bind(&app2_id)
    .execute(&pool)
    .await
    .unwrap();

    // İntervalı keçmiş tətbiqləri seçən sorğu:
    let eligible_apps: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM applications \
         WHERE auto_deploy_enabled = 1 \
         AND (last_auto_deploy_check IS NULL OR datetime(last_auto_deploy_check, '+' || auto_deploy_interval || ' minutes') <= datetime('now'))"
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    assert_eq!(eligible_apps.len(), 1, "Yalnız vaxtı çatmış tətbiq seçilməlidir");
    assert_eq!(eligible_apps[0], app1_id, "Seçilən tətbiq ready-app olmalıdır");
}

#[tokio::test]
async fn test_git_watcher_token_masking_in_logs_and_error_output() {
    use masterdeploy_rust::utils::{mask_git_credentials, add_activity_log_pro};

    let pool = setup_watcher_test_db().await;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS activity_logs (
            id TEXT PRIMARY KEY,
            message TEXT NOT NULL,
            log_type TEXT NOT NULL,
            module TEXT,
            operator_name TEXT,
            target_id TEXT,
            ip_address TEXT,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    let secret_token = "ghp_MockSecretTokenValue987654321";
    let fake_stderr = format!(
        "fatal: repository 'https://x-access-token:{}@github.com/company/private-repo.git' not found\nremote: Invalid username or token: {}",
        secret_token, secret_token
    );

    // 1. Check direct masking function
    let masked = mask_git_credentials(&fake_stderr);
    assert!(!masked.contains(secret_token), "Secret token must never be present in masked text");
    assert!(masked.contains("https://x-access-token:******@github.com/company/private-repo.git"));
    assert!(masked.contains("Invalid username or token: ******"));

    // 2. Check activity log storage
    add_activity_log_pro(
        &pool,
        &format!("[Auto-Deploy Xətası] 'test-app' üçün git ls-remote uğursuz oldu: {}", masked.trim()),
        "error",
        Some("Auto-Deploy"),
        Some("system"),
        Some("test-app-id"),
        None,
    ).await;

    let log_msg: String = sqlx::query_scalar("SELECT message FROM activity_logs WHERE target_id = 'test-app-id'")
        .fetch_one(&pool)
        .await
        .unwrap();

    assert!(!log_msg.contains(secret_token), "Database activity logs must never contain the secret token");
    assert!(log_msg.contains("******"), "Database activity logs must contain masked placeholder");
}
