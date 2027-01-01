use masterdeploy_rust::{
    deploy::{self, wait_for_gateway_target_ready_at},
    executor::RealCommandExecutor,
};
use serde_json::json;
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn now_unix() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

async fn setup_db() -> (SqlitePool, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("md-r6-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let pool = masterdeploy_rust::db::init_db_at(&dir.join("test.db")).await.unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS gateway_public(
            slug TEXT PRIMARY KEY,
            primary_id TEXT NOT NULL,
            backup_id TEXT,
            health TEXT NOT NULL,
            revision TEXT NOT NULL
        )"
    )
    .execute(&pool)
    .await
    .unwrap();
    (pool, dir)
}

#[tokio::test]
async fn r6_gateway_ack_valid_stale_backup_only_sql_error_and_unrouted() {
    let (pool, dir) = setup_db().await;
    let status_file = dir.join("status.json");
    let t_now = now_unix();

    // 1. Unrouted app -> returns true even with no status.json
    assert!(
        wait_for_gateway_target_ready_at(&pool, &status_file, "app-none", "c1", 40001, Duration::from_millis(50), Some(t_now)).await,
        "app with zero Gateway routes must not block"
    );

    // 2. Primary route: fresh matching ack -> true
    sqlx::query("INSERT INTO gateway_public VALUES ('p.test.invalid', 'app-p', NULL, '/', 'rev-1')")
        .execute(&pool).await.unwrap();
    std::fs::write(&status_file, serde_json::to_string(&json!({
        "time": t_now,
        "routes": {
            "p.test.invalid": {
                "active": true,
                "pending": false,
                "revision": "rev-1",
                "active_container_name": "p-cand-1",
                "active_host_port": 41001
            }
        }
    })).unwrap()).unwrap();
    assert!(
        wait_for_gateway_target_ready_at(&pool, &status_file, "app-p", "p-cand-1", 41001, Duration::from_millis(50), Some(t_now - 1.0)).await,
        "fresh matching primary ack must pass"
    );

    // 3. Stale report with SAME container & port (time < not_before_unix) -> false!
    assert!(
        !wait_for_gateway_target_ready_at(&pool, &status_file, "app-p", "p-cand-1", 41001, Duration::from_millis(50), Some(t_now + 5.0)).await,
        "stale same-name report before handover start must be rejected"
    );

    // 4. Report older than 90s -> false!
    std::fs::write(&status_file, serde_json::to_string(&json!({
        "time": t_now - 120.0,
        "routes": {
            "p.test.invalid": {
                "active": true, "pending": false, "revision": "rev-1",
                "active_container_name": "p-cand-1", "active_host_port": 41001
            }
        }
    })).unwrap()).unwrap();
    assert!(
        !wait_for_gateway_target_ready_at(&pool, &status_file, "app-p", "p-cand-1", 41001, Duration::from_millis(50), None).await,
        "expired >90s status report must be rejected"
    );

    // 5. Backup-only role route: missing backup_* -> false; matching backup_* -> true!
    sqlx::query("INSERT INTO gateway_public VALUES ('b.test.invalid', 'other-primary', 'app-b', '/', 'rev-b')")
        .execute(&pool).await.unwrap();
    std::fs::write(&status_file, serde_json::to_string(&json!({
        "time": t_now,
        "routes": {
            "b.test.invalid": {
                "active": true, "pending": false, "revision": "rev-b",
                "active_container_name": "other-c", "active_host_port": 42000
            }
        }
    })).unwrap()).unwrap();
    assert!(
        !wait_for_gateway_target_ready_at(&pool, &status_file, "app-b", "b-cand-1", 41002, Duration::from_millis(50), Some(t_now - 1.0)).await,
        "backup-only route without backup_container_name must fail closed"
    );
    std::fs::write(&status_file, serde_json::to_string(&json!({
        "time": t_now,
        "routes": {
            "b.test.invalid": {
                "active": true, "pending": false, "revision": "rev-b",
                "active_container_name": "other-c", "active_host_port": 42000,
                "backup_container_name": "b-cand-1", "backup_host_port": 41002
            }
        }
    })).unwrap()).unwrap();
    assert!(
        wait_for_gateway_target_ready_at(&pool, &status_file, "app-b", "b-cand-1", 41002, Duration::from_millis(50), Some(t_now - 1.0)).await,
        "backup-only route with matching backup_container_name/port must pass"
    );

    // 6. SQL schema error (missing backup_id column) -> fail closed (false)!
    sqlx::query("DROP TABLE gateway_public").execute(&pool).await.unwrap();
    sqlx::query("CREATE TABLE gateway_public(slug TEXT PRIMARY KEY, primary_id TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    assert!(
        !wait_for_gateway_target_ready_at(&pool, &status_file, "app-p", "p-cand-1", 41001, Duration::from_millis(50), None).await,
        "SQL error querying gateway_public must fail closed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn r6_startup_recovery_and_deploy_blocked_on_deleting_or_delete_failed() {
    let (pool, dir) = setup_db().await;
    sqlx::query(
        "INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status)
         VALUES ('srv-1', 'local', 'local', 'root', '', 'trusted')"
    )
    .execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO applications (
            id, name, repo_url, branch, port, server_id, status,
            pending_container_name, pending_host_port, pending_container_port, pending_deploy_id
         ) VALUES (
            'app-del', 'del-demo', 'https://example.invalid/r.git', 'main', 8080, 'srv-1', 'deleting',
            'del-demo-cand-1', 41099, 8080, 'dep-1'
         )"
    )
    .execute(&pool).await.unwrap();

    // Deploy must be rejected while deleting
    let exec: Arc<dyn masterdeploy_rust::executor::CommandExecutor> = Arc::new(RealCommandExecutor::new());
    let err_del = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-del".into(), false).await;
    assert!(err_del.is_err(), "deploy must be blocked while deleting");

    // Panel restart transitions deleting -> delete_failed and clears stale pending_*
    deploy::recover_deployments_on_startup(&pool).await;
    let (st, err_txt, pending_name): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, runtime_error, pending_container_name FROM applications WHERE id = 'app-del'"
    )
    .fetch_one(&pool).await.unwrap();
    assert_eq!(st, "delete_failed");
    assert!(err_txt.is_some());
    assert!(pending_name.is_none());

    // Deploy must ALSO be rejected while delete_failed
    let err_df = deploy::trigger_deployment_impl(pool.clone(), exec, "app-del".into(), false).await;
    assert!(err_df.is_err(), "deploy must be blocked while delete_failed");

    let _ = std::fs::remove_dir_all(&dir);
}
