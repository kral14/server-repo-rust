use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use sqlx::SqlitePool;

use masterdeploy_rust::db::init_db_at;
use masterdeploy_rust::deploy::{finalize_deploy_with_details, DeployFinalizeDetails};
use masterdeploy_rust::executor::{CommandExecutor, RealCommandExecutor};
use masterdeploy_rust::models::UpdateApplicationInput;
use masterdeploy_rust::AppState;

async fn setup_fixture() -> SqlitePool {
    let dir = std::env::temp_dir().join(format!("md_r4_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = init_db_at(&dir.join("test.db")).await.expect("init_db_at");
    for q in [
        "INSERT OR REPLACE INTO servers (id,name,ip,ssh_user,ssh_key,host_key_status) VALUES ('local-server-id','Local','local','root','','local')",
        "INSERT INTO applications (id,name,repo_url,branch,port,server_id,status,app_ready,service_kind,active_service_kind,active_container_name,active_host_port,active_container_port,active_health_path,active_health_expected,active_built_sha) VALUES ('r4-app','r4-app','https://example.invalid/r4.git','main',8082,'local-server-id','running',1,'web','web','r4-app',8082,8080,'/health-v1','200','v1')",
        "INSERT INTO deployments (id,application_id,status,logs) VALUES ('d1','r4-app','success',''),('d2','r4-app','building','')",
        "UPDATE applications SET current_deployment_id='d2' WHERE id='r4-app'",
    ] {
        sqlx::query(q).execute(&db).await.unwrap();
    }
    db
}

#[tokio::test]
async fn r4_cancelled_deployment_cannot_commit_success_or_stop_v1() {
    let db = setup_fixture().await;
    let exec: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::new());
    sqlx::query("UPDATE deployments SET status='cancelled' WHERE id='d2'").execute(&db).await.unwrap();

    let committed = finalize_deploy_with_details(
        &db,
        &exec,
        "d2",
        "r4-app",
        "success",
        Some("running"),
        DeployFinalizeDetails {
            update_active_snapshot: true,
            active_host_port: Some(9092),
            built_sha: Some("v2"),
            app_ready: Some(1),
            ..Default::default()
        },
    )
    .await;
    assert!(!committed, "cancelled deployment must never commit success");
    let row: (String, String, i64, String) = sqlx::query_as(
        "SELECT (SELECT status FROM deployments WHERE id='d1'), (SELECT status FROM deployments WHERE id='d2'), active_host_port, active_built_sha FROM applications WHERE id='r4-app'"
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(row.0, "success");
    assert_eq!(row.1, "cancelled");
    assert_eq!(row.2, 8082);
    assert_eq!(row.3, "v1");
}

#[tokio::test]
async fn r4_idempotent_repeat_completion_is_harmless() {
    let db = setup_fixture().await;
    let exec: Arc<dyn CommandExecutor> = Arc::new(RealCommandExecutor::new());
    let first = finalize_deploy_with_details(
        &db,
        &exec,
        "d2",
        "r4-app",
        "success",
        Some("running"),
        DeployFinalizeDetails {
            update_active_snapshot: true,
            active_host_port: Some(9092),
            built_sha: Some("v2"),
            app_ready: Some(1),
            ..Default::default()
        },
    )
    .await;
    assert!(first);

    // Repeat call with stale SHA must be ignored cleanly (idempotent no-op)
    let second = finalize_deploy_with_details(
        &db,
        &exec,
        "d2",
        "r4-app",
        "success",
        Some("running"),
        DeployFinalizeDetails {
            update_active_snapshot: true,
            active_host_port: Some(7777),
            built_sha: Some("stale"),
            app_ready: Some(0),
            ..Default::default()
        },
    )
    .await;
    assert!(!second);
    let row: (i64, String, i64) = sqlx::query_as(
        "SELECT active_host_port, active_built_sha, app_ready FROM applications WHERE id='r4-app'"
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(row, (9092, "v2".into(), 1));
}

#[tokio::test]
async fn r4_editing_next_service_kind_to_worker_preserves_active_web_readiness() {
    let db = setup_fixture().await;
    let state = AppState {
        db: db.clone(),
        executor: Arc::new(RealCommandExecutor::new()),
        auth_config: Arc::new(masterdeploy_rust::auth::AuthConfig::new()),
        status_probe: Arc::new(masterdeploy_rust::status_probe::StatusProbeManager::new()),
        deploy_queue: Arc::new(masterdeploy_rust::deploy_queue::DeployQueueManager::new()),
    };
    let input: UpdateApplicationInput = serde_json::from_str(
        r#"{"service_kind":"worker","port":9099,"health_path":"/health-v2"}"#
    )
    .unwrap();
    let _ = masterdeploy_rust::applications::update_application(State(state), AxumPath("r4-app".into()), Json(input))
        .await
        .unwrap();
    let row: (String, String, i64, i64, i64) = sqlx::query_as(
        "SELECT service_kind, active_service_kind, port, active_host_port, app_ready FROM applications WHERE id='r4-app'"
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(row, ("worker".into(), "web".into(), 9099, 8082, 1));
}
