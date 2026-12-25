use sqlx::SqlitePool;
use uuid::Uuid;

#[tokio::test]
async fn test_activity_logging_pro() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();

    sqlx::query(
        "CREATE TABLE activity_logs (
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

    let log_id = Uuid::new_v4().to_string();
    let message = "Test auto-deploy system updated";
    let log_type = "success";
    let module = Some("Git");
    let operator_name = Some("system");
    let target_id = Some("test-app-123");
    let ip_address = Some("127.0.0.1");

    sqlx::query(
        "INSERT INTO activity_logs (id, message, log_type, module, operator_name, target_id, ip_address) \
         VALUES (?, ?, ?, ?, ?, ?, ?)"
    )
    .bind(&log_id)
    .bind(message)
    .bind(log_type)
    .bind(module)
    .bind(operator_name)
    .bind(target_id)
    .bind(ip_address)
    .execute(&pool)
    .await
    .unwrap();

    let row: (String, String, String, Option<String>, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT id, message, log_type, module, operator_name, target_id, ip_address FROM activity_logs WHERE id = ?"
    )
    .bind(&log_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(row.0, log_id);
    assert_eq!(row.1, message);
    assert_eq!(row.2, log_type);
    assert_eq!(row.3, Some("Git".to_string()));
    assert_eq!(row.4, Some("system".to_string()));
    assert_eq!(row.5, Some("test-app-123".to_string()));
    assert_eq!(row.6, Some("127.0.0.1".to_string()));
}

#[tokio::test]
async fn test_ssh_keys_management_crud() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();

    sqlx::query(
        "CREATE TABLE ssh_keys (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT,
            private_key TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    sqlx::query(
        "CREATE TABLE servers (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            ip TEXT NOT NULL,
            ssh_user TEXT NOT NULL,
            ssh_key TEXT NOT NULL,
            ssh_key_id TEXT REFERENCES ssh_keys(id),
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );"
    ).execute(&pool).await.unwrap();

    let key_id = Uuid::new_v4().to_string();
    let key_name = "Test-Key-Oracle";
    let key_desc = Some("Oracle Cloud private key".to_string());
    let private_key = "---BEGIN OPENSSH PRIVATE KEY---";

    sqlx::query("INSERT INTO ssh_keys (id, name, description, private_key) VALUES (?, ?, ?, ?)")
        .bind(&key_id)
        .bind(key_name)
        .bind(&key_desc)
        .bind(private_key)
        .execute(&pool)
        .await
        .unwrap();

    let key_row: (String, String, Option<String>) = sqlx::query_as(
        "SELECT id, name, description FROM ssh_keys WHERE id = ?"
    )
    .bind(&key_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(key_row.0, key_id);
    assert_eq!(key_row.1, key_name);
    assert_eq!(key_row.2, key_desc);

    let server_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key, ssh_key_id) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&server_id)
        .bind("Oracle-VM-1")
        .bind("132.145.76.194")
        .bind("ubuntu")
        .bind("local")
        .bind(&key_id)
        .execute(&pool)
        .await
        .unwrap();

    let used_servers: Option<String> = sqlx::query_scalar(
        "SELECT (SELECT GROUP_CONCAT(s.name, ', ') FROM servers s WHERE s.ssh_key_id = k.id) FROM ssh_keys k WHERE k.id = ?"
    )
    .bind(&key_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(used_servers, Some("Oracle-VM-1".to_string()));
}

#[tokio::test]
async fn test_wal_safe_online_backup_and_restore_integrity() {
    use masterdeploy_rust::db::backup_database;
    use std::fs;
    let temp_dir = std::env::temp_dir();
    let db_path = temp_dir.join(format!("test_src_{}.db", Uuid::new_v4()));
    let backup_path = temp_dir.join(format!("test_dst_{}.db", Uuid::new_v4()));

    let conn_str = format!("sqlite://{}?mode=rwc", db_path.to_string_lossy());
    let pool = SqlitePool::connect(&conn_str).await.unwrap();

    sqlx::query("PRAGMA journal_mode = WAL;").execute(&pool).await.unwrap();
    sqlx::query("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO items (name) VALUES ('alpha'), ('beta');").execute(&pool).await.unwrap();

    // 1st Backup
    backup_database(&pool, &backup_path.to_string_lossy()).await.expect("First backup should succeed");
    assert!(backup_path.exists(), "Backup file must exist");

    // Verify backup integrity
    let bkp_conn_str = format!("sqlite://{}?mode=ro", backup_path.to_string_lossy());
    let bkp_pool = SqlitePool::connect(&bkp_conn_str).await.unwrap();
    let count: (i64,) = sqlx::query_as("SELECT count(*) FROM items").fetch_one(&bkp_pool).await.unwrap();
    assert_eq!(count.0, 2);
    bkp_pool.close().await;

    // Insert more data to source
    sqlx::query("INSERT INTO items (name) VALUES ('gamma');").execute(&pool).await.unwrap();

    // 2nd Backup: Overwrite test (verifies remove_file before VACUUM INTO)
    backup_database(&pool, &backup_path.to_string_lossy()).await.expect("Second backup overwrite should succeed");

    let bkp_pool2 = SqlitePool::connect(&bkp_conn_str).await.unwrap();
    let count2: (i64,) = sqlx::query_as("SELECT count(*) FROM items").fetch_one(&bkp_pool2).await.unwrap();
    assert_eq!(count2.0, 3);
    bkp_pool2.close().await;
    pool.close().await;

    // Cleanup
    let _ = fs::remove_file(&db_path);
    let _ = fs::remove_file(&backup_path);
}

#[tokio::test]
async fn test_backup_failure_preserves_previous_backup() {
    use masterdeploy_rust::db::backup_database;
    use std::fs;

    let temp_dir = std::env::temp_dir();
    let db_path = temp_dir.join(format!("test_src_fail_{}.db", Uuid::new_v4()));
    let backup_path = temp_dir.join(format!("test_dst_fail_{}.db", Uuid::new_v4()));

    // 1. Create a previous valid backup with known content
    let original_content = b"ORIGINAL_VALID_BACKUP_CONTENT_PRESERVED";
    fs::write(&backup_path, original_content).unwrap();

    // 2. Connect to an in-memory or closed pool that will fail VACUUM INTO
    let conn_str = format!("sqlite://{}?mode=rwc", db_path.to_string_lossy());
    let pool = SqlitePool::connect(&conn_str).await.unwrap();
    pool.close().await; // Close pool intentionally to force VACUUM error

    // 3. Attempt backup; it must fail
    let res = backup_database(&pool, &backup_path.to_string_lossy()).await;
    assert!(res.is_err(), "Backup on closed pool must return error");

    // 4. Assert previous backup file is preserved completely intact!
    assert!(backup_path.exists(), "Previous backup file must still exist after failure");
    let current_content = fs::read(&backup_path).unwrap();
    assert_eq!(current_content, original_content, "Previous backup content must be preserved intact on failure");

    // Cleanup
    let _ = fs::remove_file(&db_path);
    let _ = fs::remove_file(&backup_path);
}
