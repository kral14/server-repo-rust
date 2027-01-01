use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    SqlitePool,
};
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

pub(crate) fn database_path() -> std::path::PathBuf {
    if let Ok(url) = std::env::var("DATABASE_URL") {
        url.into()
    } else if Path::new("/.dockerenv").exists() || (cfg!(target_family = "unix") && Path::new("/app/data").exists()) {
        "/app/data/masterdeploy.db".into()
    } else {
        "masterdeploy.db".into()
    }
}

pub async fn init_db() -> Result<SqlitePool, sqlx::Error> {
    let path = database_path();
    if let Some(parent) = path.parent().filter(|parent| *parent == Path::new("/app/data")) {
        std::fs::create_dir_all(parent).ok();
    }
    init_db_at(&path).await
}

pub async fn init_db_at(db_path: &Path) -> Result<SqlitePool, sqlx::Error> {
    open_db(db_path, true).await
}

// A restored Desktop container may temporarily see an empty mount. Do not
// run migrations, create a token or overwrite a backup in that filesystem.
pub async fn open_configured_db() -> Result<SqlitePool, sqlx::Error> {
    open_db(&database_path(), false).await
}

async fn open_db(db_path: &Path, allow_setup: bool) -> Result<SqlitePool, sqlx::Error> {
    if !allow_setup {
        if !db_path.is_file() {
            return Err(sqlx::Error::RowNotFound);
        }
        // Validate before enabling WAL or applying migrations on any file.
        let read_only = SqliteConnectOptions::new()
            .filename(db_path)
            .read_only(true)
            .busy_timeout(Duration::from_secs(2));
        let mut probe = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&read_only).await?;
        sqlx::query("SELECT 1 FROM users LIMIT 1")
            .fetch_one(&mut probe)
            .await?;
    }
    let connect_options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(allow_setup)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(30));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(connect_options)
        .await?;

    if !allow_setup {
        sqlx::query("SELECT 1 FROM users LIMIT 1")
            .fetch_one(&pool)
            .await?;
    }

    // 1. Run sqlx migrations automatically with detailed logging
    println!("[INFO] 🔍 Verilənlər bazası miqrasiyaları yoxlanılır...");
    match sqlx::migrate!("./migrations").run(&pool).await {
        Ok(_) => {
            println!("[SUCCESS] ✅ Bütün SQL miqrasiyaları uğurla tətbiq edildi (Multi-node plugins və Tunnels aktivdir).");
        }
        Err(e) => {
            eprintln!("[WARN] ⚠️ Verilənlər bazası miqrasiya bildirişi (safe fallback): {}", e);
        }
    }

    // 1.1 Təhlükəsiz fallback: Əgər miqrasiya faylı checksum xətası ilə atlansa belə cədvəllərin mövcudluğunu zəmanətə alırıq
    let _ = sqlx::query(
        "CREATE TABLE IF NOT EXISTS server_plugins (
            id TEXT PRIMARY KEY,
            server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
            plugin_name TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'installed',
            config_json TEXT,
            installed_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            UNIQUE(server_id, plugin_name)
        );"
    ).execute(&pool).await;

    // 1.2 Server host-key təhlükəsizlik sütunlarının fallback əlavə olunması (köhnə qeydlər üçün)
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_status TEXT NOT NULL DEFAULT 'unverified'").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_algorithm TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_fingerprint TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_public TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_trusted_at DATETIME").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_last_seen_at DATETIME").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_mismatch_fingerprint TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_mismatch_algorithm TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE servers ADD COLUMN host_key_mismatch_public TEXT").execute(&pool).await;
    let _ = sqlx::query("UPDATE servers SET host_key_status = 'local' WHERE lower(trim(ip)) = 'local'").execute(&pool).await;
    let _ = sqlx::query("UPDATE servers SET host_key_status = 'unverified' WHERE lower(trim(ip)) != 'local' AND (host_key_status IS NULL OR host_key_status = '' OR host_key_status = 'local')").execute(&pool).await;

    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN tunnel_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN backup_cloudflare_url TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN backup_tunnel_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN current_deployment_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN deploy_generation INTEGER DEFAULT 0").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN runtime_status TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN runtime_checked_at DATETIME").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN runtime_error TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN runtime_latency_ms INTEGER").execute(&pool).await;
    // Build Plan / Port Separation / Readiness / Safe Rollback (additive, backwards-compatible)
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN container_port INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN build_context TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN health_path TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN health_expected_status TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN service_kind TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN build_mode TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN registry_username TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_built_sha TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_built_image_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_deploy_status TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_deploy_error TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN running_version TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN app_ready INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_health_code INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_health_checked_at DATETIME").execute(&pool).await;
    // Round 3: active serving version snapshot (separated from editable next-deploy settings!)
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_container_name TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_host_port INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_container_port INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_health_path TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_health_expected TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_service_kind TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_image_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN active_built_sha TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_deploy_downtime_ms INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN deploy_strategy TEXT").execute(&pool).await;
    // Round 6: staged candidate metadata for fail-closed Gateway handover confirmation
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_container_name TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_host_port INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_container_port INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN delete_cleanup_done INTEGER NOT NULL DEFAULT 0").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_deploy_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_health_path TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_health_expected TEXT").execute(&pool).await;
    sqlx::query("CREATE TABLE IF NOT EXISTS gateway_cleanup (
        deploy_id TEXT PRIMARY KEY, app_id TEXT NOT NULL, server_id TEXT NOT NULL, candidate TEXT NOT NULL
    )").execute(&pool).await?;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN pending_old_id TEXT").execute(&pool).await;
    // Preserve the previous container by immutable Docker ID until the committed route is live.
    sqlx::query("CREATE TRIGGER IF NOT EXISTS gateway_queue_previous
        AFTER UPDATE OF pending_deploy_id ON applications
        WHEN OLD.pending_deploy_id IS NOT NULL AND NEW.pending_deploy_id IS NULL
          AND NEW.active_container_name = OLD.pending_container_name AND length(OLD.pending_old_id) = 64
        BEGIN
            INSERT OR IGNORE INTO gateway_cleanup VALUES
                (OLD.pending_deploy_id, OLD.id, OLD.server_id, 'id:' || OLD.pending_old_id);
        END").execute(&pool).await?;
    // A rollback and the cleanup ticket are durable together, even across panel restarts.
    sqlx::query("CREATE TRIGGER IF NOT EXISTS gateway_queue_rejected
        AFTER UPDATE OF pending_deploy_id ON applications
        WHEN OLD.pending_deploy_id IS NOT NULL AND OLD.pending_container_name IS NOT NULL
          AND NEW.pending_deploy_id IS NOT OLD.pending_deploy_id
          AND NEW.active_container_name IS NOT OLD.pending_container_name
        BEGIN
            INSERT OR IGNORE INTO gateway_cleanup VALUES
                (OLD.pending_deploy_id, OLD.id, OLD.server_id, OLD.pending_container_name);
        END").execute(&pool).await?;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN built_sha TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN built_image_id TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN build_plan_json TEXT").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN health_status_code INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN health_checked_at DATETIME").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN rollback_status TEXT").execute(&pool).await;

    // PostgreSQL layihə bazalarının qeydiyyat cədvəli
    let _ = sqlx::query(
        "CREATE TABLE IF NOT EXISTS postgres_databases (
            id TEXT PRIMARY KEY,
            server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
            app_name TEXT NOT NULL,
            db_name TEXT NOT NULL,
            db_user TEXT NOT NULL,
            db_password TEXT NOT NULL,
            port INTEGER NOT NULL DEFAULT 5432,
            connection_string TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            UNIQUE(server_id, db_name)
        );"
    ).execute(&pool).await;

    let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_postgres_db_server ON postgres_databases(server_id)").execute(&pool).await;
    let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_activity_logs_created_at ON activity_logs(created_at DESC)").execute(&pool).await;



    // 2. Data Migration: Migrate existing ssh keys from servers.ssh_key to ssh_keys table
    // Fetch all servers that have a plain text ssh_key, but no ssh_key_id associated yet.
    let unmigrated_servers: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id, name, ssh_key FROM servers WHERE ssh_key_id IS NULL AND ssh_key != 'local'"
    )
    .fetch_all(&pool)
    .await?;

    for (server_id, server_name, ssh_key_content) in unmigrated_servers {
        if !ssh_key_content.trim().is_empty() {
            let key_id = Uuid::new_v4().to_string();
            let key_name = format!("{}-key", server_name);
            let description = format!("Migrated key from server {}", server_name);

            // Insert into ssh_keys
            let _ = sqlx::query(
                "INSERT INTO ssh_keys (id, name, description, private_key) VALUES (?, ?, ?, ?)"
            )
            .bind(&key_id)
            .bind(&key_name)
            .bind(&description)
            .bind(&ssh_key_content)
            .execute(&pool)
            .await;

            // Update server link
            let _ = sqlx::query("UPDATE servers SET ssh_key_id = ? WHERE id = ?")
                .bind(&key_id)
                .bind(&server_id)
                .execute(&pool)
                .await;
        }
    }

    // Seed default local server if empty
    if let Ok(row_count) = sqlx::query_scalar::<_, i32>("SELECT COUNT(*) FROM servers").fetch_one(&pool).await {
        if row_count == 0 {
            let local_id = "local-server-id";
            let _ = sqlx::query("INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status) VALUES (?, 'Local Host', 'local', 'local', 'local', 'local')")
                .bind(local_id)
                .execute(&pool)
                .await;
        }
    }

    // Restore correct server_id for applications that were misassigned to local/master server
    let _ = sqlx::query(
        "UPDATE applications SET server_id = (SELECT id FROM servers WHERE ip = '132.145.76.194') \
         WHERE (name = 'yeni-test' OR name = 'mezuniyyet-newapi') \
         AND server_id = 'local-server-id' \
         AND EXISTS (SELECT 1 FROM servers WHERE ip = '132.145.76.194')"
    )
    .execute(&pool)
    .await;

    // Restore empty ssh_key values using ssh_key_id from ssh_keys table
    let _ = sqlx::query(
        "UPDATE servers SET ssh_key = (SELECT private_key FROM ssh_keys WHERE ssh_keys.id = servers.ssh_key_id) \
         WHERE (ssh_key IS NULL OR ssh_key = '' OR ssh_key = '-' OR LENGTH(ssh_key) < 20) \
         AND ssh_key_id IS NOT NULL"
    )
    .execute(&pool)
    .await;

    // 3. Auto-Deploy ağıllı idarəetmə sütunlarının təhlükəsiz əlavə olunması
    sqlx::query("CREATE TABLE IF NOT EXISTS github_profiles(id TEXT PRIMARY KEY,label TEXT NOT NULL,token TEXT NOT NULL UNIQUE)").execute(&pool).await?;
    if sqlx::query_scalar::<_,i64>("SELECT count(*) FROM pragma_table_info('applications') WHERE name='github_profile'").fetch_one(&pool).await? == 0 {
        sqlx::query("ALTER TABLE applications ADD COLUMN github_profile TEXT REFERENCES github_profiles(id)").execute(&pool).await?;
    }
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN auto_deploy_enabled INTEGER DEFAULT 0").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN auto_deploy_interval INTEGER DEFAULT 15").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN auto_deploy_timeout INTEGER DEFAULT 10").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE applications ADD COLUMN last_auto_deploy_check DATETIME").execute(&pool).await;

    // 4. Qlobal sistem və arxa plan xidmətləri sazlamaları cədvəli
    let _ = sqlx::query(
        "CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        )"
    ).execute(&pool).await;

    let _ = sqlx::query("INSERT OR IGNORE INTO settings (key, value) VALUES ('bg_autodeploy_enabled', '1')").execute(&pool).await;
    let _ = sqlx::query("INSERT OR IGNORE INTO settings (key, value) VALUES ('bg_autoclean_enabled', '1')").execute(&pool).await;
    let _ = sqlx::query("INSERT OR IGNORE INTO settings (key, value) VALUES ('bg_autoclean_days', '30')").execute(&pool).await;

    // 5. Index-lər: Deployments cədvəli üzrə sürətli axtarış və kilidlənmənin qarşısının alınması
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN finished_at DATETIME").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN log_bytes INTEGER").execute(&pool).await;
    let _ = sqlx::query("ALTER TABLE deployments ADD COLUMN log_revision INTEGER DEFAULT 1").execute(&pool).await;
    let _ = sqlx::query("UPDATE deployments SET log_bytes = COALESCE(LENGTH(CAST(logs AS BLOB)), 0) WHERE log_bytes IS NULL").execute(&pool).await;
    let _ = sqlx::query("UPDATE deployments SET log_revision = 1 WHERE log_revision IS NULL").execute(&pool).await;
    let _ = sqlx::query("UPDATE deployments SET finished_at = created_at WHERE finished_at IS NULL AND status IN ('success', 'failed', 'stopped')").execute(&pool).await;
    let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_app_status ON deployments (application_id, status)").execute(&pool).await;
    let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_app_created ON deployments (application_id, created_at DESC)").execute(&pool).await;
    let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_deployments_summary ON deployments (application_id, created_at DESC, id, status, finished_at)").execute(&pool).await;
    let _ = sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS trg_deployments_log_bytes_ins
         AFTER INSERT ON deployments
         WHEN NEW.log_bytes IS NULL OR NEW.log_revision IS NULL
         BEGIN
             UPDATE deployments
             SET log_bytes = COALESCE(NEW.log_bytes, LENGTH(CAST(NEW.logs AS BLOB)), 0),
                 log_revision = COALESCE(NEW.log_revision, 1)
             WHERE id = NEW.id;
         END;"
    ).execute(&pool).await;
    let _ = sqlx::query("DROP TRIGGER IF EXISTS trg_deployments_log_bytes_upd").execute(&pool).await;
    let _ = sqlx::query(
        "CREATE TRIGGER trg_deployments_log_bytes_upd
         AFTER UPDATE OF logs ON deployments
         WHEN NEW.log_bytes IS OLD.log_bytes
         BEGIN
             UPDATE deployments
             SET log_bytes = COALESCE(LENGTH(CAST(NEW.logs AS BLOB)), 0)
             WHERE id = NEW.id;
         END;"
    ).execute(&pool).await;
    let _ = sqlx::query("DROP TRIGGER IF EXISTS trg_deployments_log_rev_upd").execute(&pool).await;
    let _ = sqlx::query(
        "CREATE TRIGGER trg_deployments_log_rev_upd
         AFTER UPDATE OF logs ON deployments
         WHEN COALESCE(NEW.log_revision, 1) = COALESCE(OLD.log_revision, 1)
              AND CAST(COALESCE(NEW.logs, '') AS BLOB) != CAST(COALESCE(OLD.logs, '') AS BLOB)
              AND SUBSTR(CAST(COALESCE(NEW.logs, '') AS BLOB), 1, LENGTH(CAST(COALESCE(OLD.logs, '') AS BLOB))) != CAST(COALESCE(OLD.logs, '') AS BLOB)
         BEGIN
             UPDATE deployments
             SET log_revision = COALESCE(OLD.log_revision, 1) + 1
             WHERE id = NEW.id;
         END;"
    ).execute(&pool).await;

    Ok(pool)
}




/// RAII-guard for atomic SQLite write transactions using `BEGIN IMMEDIATE`.
///
/// Properties:
/// 1. Issues `BEGIN IMMEDIATE` to immediately acquire a reserved write lock, preventing
///    read-to-write upgrade deadlocks (SQLITE_BUSY) under concurrent writes.
/// 2. If dropped without calling `commit()`, it detaches the connection from the pool.
///    Closing the detached SQLite handle automatically aborts/rolls back the pending transaction
///    at the C-library level, ensuring that an uncommitted transaction is NEVER returned to the pool!
/// 3. Provides explicit `.rollback().await` for orderly rollback inside async error handlers.
pub struct ImmediateTx {
    conn: Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>,
    committed: bool,
}

impl ImmediateTx {
    pub async fn begin(pool: &SqlitePool) -> Result<Self, String> {
        let mut conn = pool.acquire().await.map_err(|e| format!("DB acquire error: {}", e))?;
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("DB transaction error: {}", e))?;
        Ok(Self {
            conn: Some(conn),
            committed: false,
        })
    }

    pub fn conn(&mut self) -> &mut sqlx::SqliteConnection {
        self.conn.as_mut().expect("ImmediateTx connection is missing")
    }

    pub async fn commit(mut self) -> Result<(), String> {
        if let Some(conn) = self.conn.as_mut() {
            // Keep ownership on failure so Drop discards the still-open transaction.
            sqlx::query("COMMIT")
                .execute(&mut **conn)
                .await
                .map_err(|e| format!("Transaction commit failed: {}", e))?;
            self.committed = true;
        }
        Ok(())
    }

    pub async fn rollback(mut self) -> Result<(), String> {
        if !self.committed {
            if let Some(conn) = self.conn.as_mut() {
                sqlx::query("ROLLBACK").execute(&mut **conn).await.map_err(|e| e.to_string())?;
                self.committed = true;
            }
        }
        Ok(())
    }
}

impl Drop for ImmediateTx {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(conn) = self.conn.take() {
                // Detach so this uncommitted connection is NOT returned to the pool!
                // Dropping the detached raw SqliteConnection closes sqlite3 handle,
                // which automatically rolls back any pending transaction in SQLite!
                let raw = conn.detach();
                drop(raw);
            }
        }
    }
}


/// Safely performs an atomic online backup of an active SQLite WAL database.
///
/// Uses SQLite's `VACUUM INTO 'destination'` command, which:
/// 1. Flushes and integrates all uncheckpointed WAL frames into the destination file.
/// 2. Performs atomic point-in-time snapshot without acquiring exclusive locks on the source DB.
/// 3. Defragments pages and produces a 100% clean, independent database copy.
pub async fn backup_database(pool: &SqlitePool, destination_path: &str) -> Result<(), String> {
    let dest_trim = destination_path.trim();
    if dest_trim.is_empty() {
        return Err("Destination backup path cannot be empty".to_string());
    }

    let dest_path = std::path::Path::new(dest_trim);
    let parent_dir = dest_path.parent().unwrap_or_else(|| std::path::Path::new("."));
    if !parent_dir.exists() {
        let _ = std::fs::create_dir_all(parent_dir);
    }

    // 1. Generate unique temporary backup file path
    let temp_backup_path = format!("{}.tmp.{}", dest_trim, uuid::Uuid::new_v4().simple());
    if std::path::Path::new(&temp_backup_path).exists() {
        let _ = std::fs::remove_file(&temp_backup_path);
    }

    // 2. Perform VACUUM INTO the temporary file
    let clean_temp_path = temp_backup_path.replace('\'', "''");
    let vacuum_query = format!("VACUUM INTO '{}'", clean_temp_path);

    if let Err(e) = sqlx::query(&vacuum_query).execute(pool).await {
        let _ = std::fs::remove_file(&temp_backup_path);
        return Err(format!("SQLite WAL atomic backup failed: {}", e));
    }

    // 3. Verify the temporary backup database integrity (closing handle on ALL exit paths)
    let verify_res: Result<(), String> = async {
        use std::str::FromStr;
        use sqlx::Connection;

        let verify_conn = format!("sqlite:{}?mode=ro", temp_backup_path);
        let verify_opts = sqlx::sqlite::SqliteConnectOptions::from_str(&verify_conn)
            .map_err(|e| format!("Invalid connection options: {}", e))?
            .busy_timeout(std::time::Duration::from_secs(5));

        let mut conn = sqlx::SqliteConnection::connect_with(&verify_opts)
            .await
            .map_err(|e| format!("Failed to connect for verification: {}", e))?;

        let check_res: Result<(String,), sqlx::Error> = sqlx::query_as("PRAGMA integrity_check")
            .fetch_one(&mut conn)
            .await;

        // Ensure connection is explicitly closed on ALL paths before continuing
        let close_res = conn.close().await;

        if let Err(e) = close_res {
            return Err(format!("Failed to close verification connection cleanly: {}", e));
        }

        match check_res {
            Ok((status,)) if status == "ok" => Ok(()),
            Ok((status,)) => Err(format!("PRAGMA integrity_check failed with status: {}", status)),
            Err(e) => Err(format!("Failed to query PRAGMA integrity_check: {}", e)),
        }
    }.await;

    if let Err(e) = verify_res {
        let _ = std::fs::remove_file(&temp_backup_path);
        return Err(format!("Backup verification failed: {}", e));
    }

    // 4. Safely replace previous backup only after success
    #[cfg(windows)]
    {
        let old_backup_path = format!("{}.old.{}", dest_trim, uuid::Uuid::new_v4().simple());
        let dest_exists = dest_path.exists();
        if dest_exists {
            // Stage existing backup with retry
            let mut staged = false;
            let mut stage_err = None;
            for attempt in 0..10 {
                match std::fs::rename(dest_path, &old_backup_path) {
                    Ok(_) => {
                        staged = true;
                        break;
                    }
                    Err(e) => {
                        stage_err = Some(e);
                        tokio::time::sleep(std::time::Duration::from_millis(20 * (attempt + 1))).await;
                    }
                }
            }
            if !staged {
                let _ = std::fs::remove_file(&temp_backup_path);
                return Err(format!("Failed to stage existing backup file: {}", stage_err.unwrap()));
            }
        }

        // Activate new backup with retry
        let mut activated = false;
        let mut act_err = None;
        for attempt in 0..15 {
            match std::fs::rename(&temp_backup_path, dest_path) {
                Ok(_) => {
                    activated = true;
                    break;
                }
                Err(e) => {
                    act_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(25 * (attempt + 1))).await;
                }
            }
        }

        if !activated {
            // Rollback: restore previous backup if it existed
            if dest_exists {
                let mut restored = false;
                let mut restore_err = None;
                for attempt in 0..10 {
                    match std::fs::rename(&old_backup_path, dest_path) {
                        Ok(_) => {
                            restored = true;
                            break;
                        }
                        Err(e) => {
                            restore_err = Some(e);
                            tokio::time::sleep(std::time::Duration::from_millis(20 * (attempt + 1))).await;
                        }
                    }
                }
                if !restored {
                    let _ = std::fs::remove_file(&temp_backup_path);
                    return Err(format!(
                        "CRITICAL: Failed to activate new backup ({}) AND rollback failed to restore previous backup ({})! Old backup preserved at: {}",
                        act_err.unwrap(),
                        restore_err.unwrap(),
                        old_backup_path
                    ));
                }
            }
            let _ = std::fs::remove_file(&temp_backup_path);
            return Err(format!("Failed to activate new backup file: {}", act_err.unwrap()));
        }

        // Success: cleanup staged old backup
        if dest_exists {
            let _ = std::fs::remove_file(&old_backup_path);
        }
    }

    #[cfg(not(windows))]
    {
        std::fs::rename(&temp_backup_path, dest_path)
            .map_err(|e| format!("Failed to atomically replace backup: {}", e))?;
    }

    Ok(())
}
