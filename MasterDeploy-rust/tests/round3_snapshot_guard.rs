use std::sync::Arc;
use masterdeploy_rust::{db::init_db_at, deploy::{finalize_deploy_with_details, DeployFinalizeDetails}, executor::{CommandExecutor,RealCommandExecutor}};

async fn fixture() -> sqlx::SqlitePool {
    let dir = std::env::temp_dir().join(format!("md_v3_guard_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = init_db_at(&dir.join("test.db")).await.unwrap();
    for q in [
        "INSERT OR REPLACE INTO servers (id,name,ip,ssh_user,ssh_key,host_key_status) VALUES ('local-server-id','Local','local','root','','local')",
        "INSERT INTO applications (id,name,repo_url,branch,port,server_id,status,app_ready,active_host_port,active_built_sha) VALUES ('fixture','fixture','https://example.invalid/test.git','main',9092,'local-server-id','running',1,8082,'v1')",
        "INSERT INTO deployments (id,application_id,status,logs) VALUES ('one','fixture','success',''),('two','fixture','building','')",
        "UPDATE applications SET current_deployment_id='two' WHERE id='fixture'",
    ] { sqlx::query(q).execute(&db).await.unwrap(); }
    db
}

fn local_executor() -> Arc<dyn CommandExecutor> { Arc::new(RealCommandExecutor::new()) }

#[tokio::test]
async fn failed_snapshot_must_not_commit_success() {
    let db = fixture().await;
    let executor = local_executor();
    sqlx::query("CREATE TRIGGER reject_snapshot BEFORE UPDATE OF active_host_port ON applications BEGIN SELECT RAISE(ABORT,'test snapshot failure'); END").execute(&db).await.unwrap();
    let details = DeployFinalizeDetails {
        update_active_snapshot:true, active_host_port:Some(9092), built_sha:Some("v2"), running_version:Some("v2"),
        app_ready:Some(1), last_deploy_status:Some("success"), ..Default::default()
    };
    let result = finalize_deploy_with_details(&db,&executor,"two","fixture","success",Some("running"),details).await;
    let row: (String,String,i64,String,Option<String>) = sqlx::query_as(
        "SELECT (SELECT status FROM deployments WHERE id='one'),(SELECT status FROM deployments WHERE id='two'),active_host_port,active_built_sha,running_version FROM applications WHERE id='fixture'"
    ).fetch_one(&db).await.unwrap();
    println!("committed={result} (v1_status, v2_status, active_port, active_sha, running_version)={row:?}");
    db.close().await;
    assert!(!result, "a rejected snapshot cannot be a successful commit");
    assert_eq!(row.0,"success");
    assert_ne!(row.1,"success");
    assert_eq!(row.2,8082);
    assert_eq!(row.3,"v1");
    assert_ne!(row.4.as_deref(),Some("v2"));
}

#[tokio::test]
async fn superseded_deploy_cannot_stop_current_success() {
    let db=fixture().await;
    sqlx::query("INSERT INTO deployments (id,application_id,status,logs) VALUES ('three','fixture','success','')").execute(&db).await.unwrap();
    sqlx::query("UPDATE deployments SET status='stopped' WHERE id='one'").execute(&db).await.unwrap();
    sqlx::query("UPDATE applications SET current_deployment_id='three',active_built_sha='v3'").execute(&db).await.unwrap();
    let result=finalize_deploy_with_details(&db,&local_executor(),"two","fixture","success",Some("running"),DeployFinalizeDetails {
        update_active_snapshot:true, built_sha:Some("v2"), ..Default::default()
    }).await;
    let row:(String,String,String)=sqlx::query_as("SELECT (SELECT status FROM deployments WHERE id='two'),(SELECT status FROM deployments WHERE id='three'),active_built_sha FROM applications WHERE id='fixture'").fetch_one(&db).await.unwrap();
    println!("stale committed={result} (v2_status,v3_status,active_sha)={row:?}");
    db.close().await;
    assert_eq!(row.1,"success");
    assert_ne!(row.0,"success");
    assert!(!result);
}

#[tokio::test]
async fn editing_next_port_must_preserve_active_v1_readiness() {
    use axum::{extract::{State, Path}, Json};
    use masterdeploy_rust::{AppState,applications::update_application,models::UpdateApplicationInput};
    let db=fixture().await;
    sqlx::query("UPDATE applications SET port=8082,service_kind='web',active_service_kind='web',active_container_name='fixture',active_container_port=8080,active_health_path='/health-v1',active_health_expected='200'").execute(&db).await.unwrap();
    let state = AppState {
        db: db.clone(),
        executor: local_executor(),
        auth_config: Arc::new(masterdeploy_rust::auth::AuthConfig::new()),
        status_probe: Arc::new(masterdeploy_rust::status_probe::StatusProbeManager::new()),
        deploy_queue: Arc::new(masterdeploy_rust::deploy_queue::DeployQueueManager::new()),
    };
    let input:UpdateApplicationInput=serde_json::from_str(r#"{"port":9092,"health_path":"/health-v2"}"#).unwrap();
    let _ = update_application(State(state),Path("fixture".into()),Json(input)).await.unwrap();
    let row:(i64,i64,i64)=sqlx::query_as("SELECT port,active_host_port,app_ready FROM applications WHERE id='fixture'").fetch_one(&db).await.unwrap();
    println!("edit (desired,active,ready)={row:?}");
    db.close().await;
    assert_eq!(row,(9092,8082,1));
}

#[tokio::test]
async fn control_valid_snapshot_can_commit() {
    let db=fixture().await;
    let result=finalize_deploy_with_details(&db,&local_executor(),"two","fixture","success",Some("running"),DeployFinalizeDetails {
        update_active_snapshot:true, active_host_port:Some(9092), built_sha:Some("v2"), running_version:Some("v2"),
        app_ready:Some(1), last_deploy_status:Some("success"), ..Default::default()
    }).await;
    let row:(String,String,i64,String,Option<String>)=sqlx::query_as("SELECT (SELECT status FROM deployments WHERE id='one'),(SELECT status FROM deployments WHERE id='two'),active_host_port,active_built_sha,running_version FROM applications WHERE id='fixture'").fetch_one(&db).await.unwrap();
    println!("control committed={result} (v1_status,v2_status,active_port,active_sha,running_version)={row:?}");
    db.close().await;
    assert!(result);
    assert_eq!(row,("stopped".into(),"success".into(),9092,"v2".into(),Some("v2".into())));
}