use async_trait::async_trait;
use masterdeploy_rust::{
    deploy,
    executor::CommandExecutor,
    models::Server,
};
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex as AsyncMutex};
use uuid::Uuid;

struct PortUnreadableExecutor {
    commands: AsyncMutex<Vec<String>>,
    inspect_old_output: String,
    cand_port_output: String,
    cancelled: AsyncMutex<HashSet<String>>,
    senders: AsyncMutex<std::collections::HashMap<String, broadcast::Sender<()>>>,
}

impl PortUnreadableExecutor {
    fn new(inspect_old_output: &str, cand_port_output: &str) -> Self {
        Self {
            commands: AsyncMutex::new(Vec::new()),
            inspect_old_output: inspect_old_output.to_string(),
            cand_port_output: cand_port_output.to_string(),
            cancelled: AsyncMutex::new(HashSet::new()),
            senders: AsyncMutex::new(std::collections::HashMap::new()),
        }
    }
}

#[async_trait]
impl CommandExecutor for PortUnreadableExecutor {
    async fn run_local(&self, _program: &str, _args: &[&str]) -> Result<(i32, String, String), String> {
        Ok((0, String::new(), String::new()))
    }
    async fn run_ssh(&self, _server: &Server, _key_path: &str, command: &str) -> Result<(i32, String, String), String> {
        self.commands.lock().await.push(command.to_string());
        Ok((0, String::new(), String::new()))
    }
    async fn run_ssh_stream(
        &self,
        _server: &Server,
        _key_path: &str,
        command: &str,
        logs: Arc<AsyncMutex<String>>,
        _deploy_id: &str,
        _db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        self.commands.lock().await.push(command.to_string());
        if command.contains("===PORT_OK===") {
            logs.lock().await.push_str("===PORT_OK===\n");
            return Ok(true);
        }
        if command.contains("docker inspect --type container --format 'SHA:") {
            logs.lock().await.push_str(&format!("{}\n", self.inspect_old_output));
            return Ok(true);
        }
        if command.contains("docker port ") && command.contains("-cand-") {
            logs.lock().await.push_str(&format!("{}\n", self.cand_port_output));
            return Ok(true);
        }
        if command.contains("docker port ") {
            logs.lock().await.push_str("41002\n");
            return Ok(true);
        }
        if command.contains("docker image inspect --format") {
            logs.lock().await.push_str("sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n");
            return Ok(true);
        }
        Ok(true)
    }
    async fn run_git_ls_remote(&self, _repo_url: &str, _branch: &str) -> Result<String, String> {
        Ok("deadbeef1234".to_string())
    }
    async fn signal_cancellation(&self, deploy_id: &str) -> Result<(), String> {
        self.cancelled.lock().await.insert(deploy_id.to_string());
        if let Some(tx) = self.senders.lock().await.get(deploy_id) {
            let _ = tx.send(());
        }
        Ok(())
    }
    async fn register_deployment(&self, deploy_id: &str) -> broadcast::Receiver<()> {
        let (tx, rx) = broadcast::channel(4);
        self.senders.lock().await.insert(deploy_id.to_string(), tx);
        rx
    }
    async fn unregister_deployment(&self, deploy_id: &str) {
        self.senders.lock().await.remove(deploy_id);
    }
}

async fn setup_isolated_db() -> (SqlitePool, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("md-r5-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let pool = masterdeploy_rust::db::init_db_at(&db_path).await.unwrap();
    sqlx::query(
        "INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_public)
         VALUES ('srv-r5', 'local-r5', 'local', 'root', '', 'trusted', 'ssh-ed25519 AAAA')"
    )
    .execute(&pool)
    .await
    .unwrap();
    (pool, dir)
}

#[tokio::test]
async fn r5_unreadable_candidate_port_aborts_without_stopping_active_v1() {
    let (pool, dir) = setup_isolated_db().await;
    sqlx::query(
        "INSERT INTO applications (
            id, name, repo_url, branch, port, container_port, server_id, status,
            deploy_type, registry_image, service_kind, app_ready,
            active_container_name, active_host_port, active_container_port, active_service_kind
         ) VALUES (
            'app-r5-port', 'demo', '', 'main', 8082, 8080, 'srv-r5', 'running',
            'image', 'ghcr.io/example/demo:v2', 'web', 1,
            'demo-cand-12345678', 41002, 8080, 'web'
         )"
    )
    .execute(&pool)
    .await
    .unwrap();

    let exec = Arc::new(PortUnreadableExecutor::new(
        "SHA: sha256:oldv1 | İmic: ghcr.io/example/demo:v1",
        "", // empty docker port output for candidate!
    ));

    let dep = deploy::trigger_deployment_impl(pool.clone(), exec.clone(), "app-r5-port".to_string(), false)
        .await
        .unwrap();

    for _ in 0..50 {
        let fin: Option<String> = sqlx::query_scalar("SELECT finished_at FROM deployments WHERE id = ?")
            .bind(&dep.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        if fin.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let (dep_status, dep_logs): (String, String) = sqlx::query_as(
        "SELECT status, logs FROM deployments WHERE id = ?"
    )
    .bind(&dep.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (app_status, app_ready, active_name, active_port): (String, Option<i64>, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT status, app_ready, active_container_name, active_host_port FROM applications WHERE id = 'app-r5-port'"
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(dep_status, "failed", "unreadable candidate port must fail deploy");
    assert!(dep_logs.contains("portu oxunmadı"), "must explain why aborted: {}", dep_logs);
    assert_eq!(app_status, "running", "V1 must remain running");
    assert_eq!(app_ready, Some(1), "V1 readiness must stay intact");
    assert_eq!(active_name.as_deref(), Some("demo-cand-12345678"));
    assert_eq!(active_port, Some(41002));

    let cmds = exec.commands.lock().await;
    assert!(
        cmds.iter().any(|c| c.contains("docker inspect --type container") && c.contains("demo-cand-12345678")),
        "must inspect ACTIVE container name 'demo-cand-12345678', not stale 'demo': {:?}", *cmds
    );
    assert!(
        !cmds.iter().any(|c| c.contains("docker stop") || c.contains("docker rename")),
        "must NEVER stop or rename V1 when candidate port is unreadable: {:?}", *cmds
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn r5_effective_container_name_helper_prefers_active_snapshot() {
    let (pool, dir) = setup_isolated_db().await;
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status, active_container_name)
         VALUES ('a1', 'demo', '', 'main', 8080, 'srv-r5', 'running', 'demo-cand-deadbeef'),
                ('a2', 'legacy', '', 'main', 8081, 'srv-r5', 'running', NULL)"
    )
    .execute(&pool)
    .await
    .unwrap();

    let a1 = masterdeploy_rust::applications::fetch_application_by_id(&pool, "a1").await.unwrap().unwrap();
    let a2 = masterdeploy_rust::applications::fetch_application_by_id(&pool, "a2").await.unwrap().unwrap();
    assert_eq!(a1.effective_container_name(), "demo-cand-deadbeef");
    assert_eq!(a2.effective_container_name(), "legacy");

    let _ = std::fs::remove_dir_all(&dir);
}
