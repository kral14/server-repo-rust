// Place beside tests/round2_remediation_tests.rs and run only tests prefixed with r5_.
// Isolated host with no /run/mdpublic/status.json. SSH and Docker are simulated.
include!("round2_remediation_tests.rs");

async fn r5_fixture() -> SqlitePool {
    assert!(!Path::new("/run/mdpublic/status.json").exists(), "Use an isolated test environment without a Gateway report");
    let db=setup_test_db().await;
    insert_remote_app(&db,"app-r5","probe-r5",8082,"web").await;
    for sql in [
        "CREATE TABLE IF NOT EXISTS gateway_public(slug TEXT PRIMARY KEY,primary_id TEXT NOT NULL,backup_id TEXT,health TEXT NOT NULL,revision TEXT NOT NULL)",
        "INSERT INTO gateway_public VALUES ('probe.projects.invalid','app-r5',NULL,'/','aabbccdd-1234-5678-9012-123456789abc')",
        "UPDATE applications SET status='running',app_ready=1,active_container_name='probe-r5',active_host_port=8082,active_container_port=8080,active_built_sha='v1' WHERE id='app-r5'"
    ] { sqlx::query(sql).execute(&db).await.unwrap(); }
    db
}

#[tokio::test]
async fn r5_absent_report_is_not_an_ack() {
    let db=r5_fixture().await;
    let ack=masterdeploy_rust::deploy::wait_for_gateway_target_ready(&db,"app-r5","probe-r5-cand-new",41008,std::time::Duration::from_millis(20)).await;
    println!("gateway route exists; report missing; ack={ack}");
    assert!(!ack, "missing Gateway status must not confirm the candidate");
}

#[tokio::test]
async fn r5_keep_v1_until_handover_is_confirmed() {
    let db=r5_fixture().await;
    let exec=Arc::new(KeyCheckingRollbackExecutor::new(false,"200","200",true));
    let dep=trigger_deployment_impl(db.clone(),exec.clone(),"app-r5".into(),false).await.unwrap();
    let mut observed=false;
    for _ in 0..300 {
        observed=exec.commands.lock().unwrap().iter().any(|c| c.contains("-cand-") && c.contains("curl -s"));
        let active: Option<String>=sqlx::query_scalar("SELECT status FROM deployments WHERE id=? AND finished_at IS NOT NULL")
            .bind(&dep.id).fetch_optional(&db).await.unwrap();
        if active.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(650)).await;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let row:(String,Option<String>,Option<String>,Option<i64>)=sqlx::query_as(
        "SELECT d.status,a.deploy_strategy,a.active_container_name,a.active_host_port FROM deployments d JOIN applications a ON d.application_id=a.id WHERE d.id=?"
    ).bind(&dep.id).fetch_one(&db).await.unwrap();
    let cmds=exec.commands.lock().unwrap();
    let old_rm=cmds.iter().any(|cmd|cmd.contains("docker rm -f") && cmd.contains("probe-r5") && !cmd.contains("-cand-") && !cmd.contains("-rb-"));
    println!("candidate_http={observed}, deployment, strategy, active, port={row:?}, old_rm_requested={old_rm}");
    assert!(observed,"the setup must actually reach the candidate health check");
    assert!(!old_rm,"V1 deletion requested without Gateway confirmation");
    assert_ne!(row.0,"success");
    assert_eq!(row.2.as_deref(),Some("probe-r5"));
    assert_eq!(row.3,Some(8082));
}