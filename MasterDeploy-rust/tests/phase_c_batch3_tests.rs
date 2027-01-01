use async_trait::async_trait;
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use masterdeploy_rust::{
    auth::{self, AuthConfig},
    create_app,
    deploy::{recover_deployments_on_startup, DeployTriggerError},
    deploy_queue::{DeployQueueConfig, DeployQueueManager},
    executor::CommandExecutor,
    git_watcher::{run_autodeploy_trigger, should_skip_autodeploy_status},
    models::{Application, Deployment, Server},
    AppState,
};
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{broadcast, Mutex as AsyncMutex, Notify};
use tower::ServiceExt;
use uuid::Uuid;

static ENV_MUTEX: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn env_lock() -> &'static AsyncMutex<()> {
    ENV_MUTEX.get_or_init(|| AsyncMutex::new(()))
}

struct QueueMockDeployExecutor {
    started_deploy_ids: Arc<AsyncMutex<Vec<String>>>,
    started_set: Arc<AsyncMutex<HashSet<String>>>,
    in_flight_deploys: Arc<AtomicUsize>,
    peak_in_flight_deploys: Arc<AtomicUsize>,
    hold_port_check: Arc<AtomicBool>,
    fail_all_streams: Arc<AtomicBool>,
    fail_deploy_ids: Arc<AsyncMutex<HashSet<String>>>,
    cancelled_ids: Arc<AsyncMutex<HashSet<String>>>,
    cancel_channels: Arc<AsyncMutex<HashMap<String, broadcast::Sender<()>>>>,
    entered_notify: Arc<Notify>,
    release_notify: Arc<Notify>,
    probe_ssh_calls: Arc<AtomicUsize>,
    hold_probe: Arc<AtomicBool>,
    probe_entered_notify: Arc<Notify>,
    probe_release_notify: Arc<Notify>,
    probe_output: Arc<AsyncMutex<String>>,
    hold_post_commit: Arc<AtomicBool>,
    post_commit_entered_notify: Arc<Notify>,
    post_commit_release_notify: Arc<Notify>,
    hold_pre_commit_after_slot: Arc<AtomicBool>,
    fail_pre_commit_after_slot: Arc<AtomicBool>,
    pre_commit_entered_notify: Arc<Notify>,
    pre_commit_release_notify: Arc<Notify>,
}

impl QueueMockDeployExecutor {
    fn new(hold_port_check: bool) -> Self {
        Self {
            started_deploy_ids: Arc::new(AsyncMutex::new(Vec::new())),
            started_set: Arc::new(AsyncMutex::new(HashSet::new())),
            in_flight_deploys: Arc::new(AtomicUsize::new(0)),
            peak_in_flight_deploys: Arc::new(AtomicUsize::new(0)),
            hold_port_check: Arc::new(AtomicBool::new(hold_port_check)),
            fail_all_streams: Arc::new(AtomicBool::new(false)),
            fail_deploy_ids: Arc::new(AsyncMutex::new(HashSet::new())),
            cancelled_ids: Arc::new(AsyncMutex::new(HashSet::new())),
            cancel_channels: Arc::new(AsyncMutex::new(HashMap::new())),
            entered_notify: Arc::new(Notify::new()),
            release_notify: Arc::new(Notify::new()),
            probe_ssh_calls: Arc::new(AtomicUsize::new(0)),
            hold_probe: Arc::new(AtomicBool::new(false)),
            probe_entered_notify: Arc::new(Notify::new()),
            probe_release_notify: Arc::new(Notify::new()),
            probe_output: Arc::new(AsyncMutex::new("true\n".to_string())),
            hold_post_commit: Arc::new(AtomicBool::new(false)),
            post_commit_entered_notify: Arc::new(Notify::new()),
            post_commit_release_notify: Arc::new(Notify::new()),
            hold_pre_commit_after_slot: Arc::new(AtomicBool::new(false)),
            fail_pre_commit_after_slot: Arc::new(AtomicBool::new(false)),
            pre_commit_entered_notify: Arc::new(Notify::new()),
            pre_commit_release_notify: Arc::new(Notify::new()),
        }
    }

    fn set_hold(&self, hold: bool) {
        self.hold_port_check.store(hold, Ordering::SeqCst);
        if !hold {
            self.release_notify.notify_waiters();
        }
    }

    #[allow(dead_code)]
    async fn add_fail_deploy(&self, deploy_id: &str) {
        self.fail_deploy_ids.lock().await.insert(deploy_id.to_string());
    }

    async fn has_started_ssh(&self, deploy_id: &str) -> bool {
        self.started_set.lock().await.contains(deploy_id)
    }

    async fn started_list(&self) -> Vec<String> {
        self.started_deploy_ids.lock().await.clone()
    }

    fn peak_in_flight(&self) -> usize {
        self.peak_in_flight_deploys.load(Ordering::SeqCst)
    }

    fn current_in_flight(&self) -> usize {
        self.in_flight_deploys.load(Ordering::SeqCst)
    }
}

struct InFlightGuard(Arc<AtomicUsize>);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl CommandExecutor for QueueMockDeployExecutor {
    async fn run_local(&self, _program: &str, _args: &[&str]) -> Result<(i32, String, String), String> {
        Ok((0, "true\n".to_string(), String::new()))
    }

    async fn run_local_shell(&self, _command: &str, _timeout: Duration) -> Result<(i32, String, String), String> {
        Ok((0, "true\n".to_string(), String::new()))
    }

    async fn run_ssh(&self, _server: &Server, _key_path: &str, command: &str) -> Result<(i32, String, String), String> {
        if command.contains("docker ps -a") || command.contains("docker ps ") {
            return Ok((0, String::new(), String::new()));
        }
        Ok((0, "ok\n".to_string(), String::new()))
    }

    async fn run_ssh_checked(
        &self,
        server: &Server,
        key_path: &str,
        command: &str,
        _timeout: Duration,
        _db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        if command.contains(".State.Running") {
            self.probe_ssh_calls.fetch_add(1, Ordering::SeqCst);
            if self.hold_probe.load(Ordering::SeqCst) {
                self.probe_entered_notify.notify_waiters();
                while self.hold_probe.load(Ordering::SeqCst) {
                    tokio::select! {
                        _ = self.probe_release_notify.notified() => {},
                        _ = tokio::time::sleep(Duration::from_millis(10)) => {},
                    }
                }
            }
            let out = self.probe_output.lock().await.clone();
            return Ok((0, out, String::new()));
        }
        self.run_ssh(server, key_path, command).await
    }

    async fn run_ssh_stream(
        &self,
        _server: &Server,
        _key_path: &str,
        command: &str,
        logs: Arc<AsyncMutex<String>>,
        deploy_id: &str,
        _db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        if self.cancelled_ids.lock().await.contains(deploy_id) {
            return Ok(false);
        }

        if self.fail_all_streams.load(Ordering::SeqCst) || self.fail_deploy_ids.lock().await.contains(deploy_id) {
            return Err("simulated SSH failure".to_string());
        }

        if command.contains("===PORT_OK===") {
            {
                let mut set = self.started_set.lock().await;
                if set.insert(deploy_id.to_string()) {
                    self.started_deploy_ids.lock().await.push(deploy_id.to_string());
                }
            }
            let cur = self.in_flight_deploys.fetch_add(1, Ordering::SeqCst) + 1;
            let mut prev = self.peak_in_flight_deploys.load(Ordering::SeqCst);
            while cur > prev {
                match self.peak_in_flight_deploys.compare_exchange_weak(
                    prev,
                    cur,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => break,
                    Err(actual) => prev = actual,
                }
            }
            let _guard = InFlightGuard(self.in_flight_deploys.clone());
            self.entered_notify.notify_waiters();

            let mut rx_opt = {
                let map = self.cancel_channels.lock().await;
                map.get(deploy_id).map(|tx| tx.subscribe())
            };

            while self.hold_port_check.load(Ordering::SeqCst) {
                if self.cancelled_ids.lock().await.contains(deploy_id) {
                    return Ok(false);
                }
                if let Some(ref mut rx) = rx_opt {
                    tokio::select! {
                        _ = self.release_notify.notified() => {},
                        _ = rx.recv() => { return Ok(false); }
                        _ = tokio::time::sleep(Duration::from_millis(15)) => {},
                    }
                } else {
                    tokio::select! {
                        _ = self.release_notify.notified() => {},
                        _ = tokio::time::sleep(Duration::from_millis(15)) => {},
                    }
                }
            }

            {
                let mut l = logs.lock().await;
                l.push_str("===PORT_OK===\n");
            }
            return Ok(true);
        }

        {
            let mut l = logs.lock().await;
            if command.contains("docker inspect") && command.contains(".State.Running") {
                l.push_str("running|true|0|\n");
            } else if command.contains("curl -s -o /dev/null -w '%{http_code}'") {
                l.push_str("200\n");
            } else if command.contains("docker inspect") && command.contains("SHA:") {
                l.push_str("Tapılmadı\n");
            } else if command.contains("[2/5]") {
                l.push_str("[SUCCESS] Repository cloned.\n[3/5] Docker image build...\n[SUCCESS] Docker image built.\n[4/5] Cleaning old...\n[5/5] Yeni konteyner...\n[SUCCESS] Tətbiq işə salındı.\n");
            } else {
                l.push_str("ok\n");
            }
        }
        Ok(true)
    }

    async fn run_git_ls_remote(&self, _repo_url: &str, _branch: &str) -> Result<String, String> {
        Ok("deadbeef123456".to_string())
    }

    async fn signal_cancellation(&self, deploy_id: &str) -> Result<(), String> {
        self.cancelled_ids.lock().await.insert(deploy_id.to_string());
        if let Some(tx) = self.cancel_channels.lock().await.get(deploy_id) {
            let _ = tx.send(());
        }
        self.release_notify.notify_waiters();
        Ok(())
    }

    async fn register_deployment(&self, deploy_id: &str) -> broadcast::Receiver<()> {
        let mut map = self.cancel_channels.lock().await;
        let tx = map
            .entry(deploy_id.to_string())
            .or_insert_with(|| broadcast::channel(8).0);
        tx.subscribe()
    }

    async fn unregister_deployment(&self, deploy_id: &str) {
        self.cancel_channels.lock().await.remove(deploy_id);
    }

    async fn after_deploy_commit_before_worker_hook(&self, _deploy_id: &str) {
        if self.hold_post_commit.load(Ordering::SeqCst) {
            self.post_commit_entered_notify.notify_waiters();
            while self.hold_post_commit.load(Ordering::SeqCst) {
                tokio::select! {
                    _ = self.post_commit_release_notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {},
                }
            }
        }
    }

    async fn before_deploy_commit_after_slot_hook(&self, _deploy_id: &str) -> Result<(), String> {
        if self.hold_pre_commit_after_slot.load(Ordering::SeqCst) {
            self.pre_commit_entered_notify.notify_waiters();
            while self.hold_pre_commit_after_slot.load(Ordering::SeqCst) {
                tokio::select! {
                    _ = self.pre_commit_release_notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {},
                }
            }
        }
        if self.fail_pre_commit_after_slot.load(Ordering::SeqCst) {
            return Err("simulated post-slot DB commit failure".to_string());
        }
        Ok(())
    }
}

async fn setup_isolated_db() -> (SqlitePool, PathBuf) {
    let dir = std::env::temp_dir().join(format!("md_pcb3_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");

    let _guard = env_lock().lock().await;
    let pool = masterdeploy_rust::db::init_db_at(&db_path).await.unwrap();
    auth::init_auth_tables(&pool).await.unwrap();

    (pool, dir)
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

async fn seed_server_and_app(pool: &SqlitePool, srv_id: &str, app_id: &str, app_name: &str, port: i64) {
    sqlx::query(
        "INSERT OR IGNORE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_public) \
         VALUES (?, ?, 'local', 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n', 'trusted', 'ssh-ed25519 AAAAtest')"
    )
    .bind(srv_id)
    .bind(format!("srv-{}", srv_id))
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) \
         VALUES (?, ?, 'https://github.com/example/demo.git', 'main', ?, ?, 'idle')"
    )
    .bind(app_id)
    .bind(app_name)
    .bind(port)
    .bind(srv_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn trigger_http(app: &axum::Router, cookie: &str, app_id: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/deploy/{}", app_id))
        .header(header::COOKIE, cookie)
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&body).to_string())
}

async fn cancel_http(app: &axum::Router, cookie: &str, deploy_id: &str) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/deploy/cancel/{}", deploy_id))
        .header(header::COOKIE, cookie)
        .header("x-md-csrf", "1")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&body).to_string())
}

async fn wait_for_started_count(exec: &QueueMockDeployExecutor, expected: usize, max_ms: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(max_ms);
    loop {
        if exec.started_list().await.len() >= expected {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("Timed out waiting for {} started deploys; got {}", expected, exec.started_list().await.len());
        }
        tokio::select! {
            _ = exec.entered_notify.notified() => {},
            _ = tokio::time::sleep(Duration::from_millis(10)) => {},
        }
    }
}

async fn wait_for_idle_queue(queue: &DeployQueueManager, max_ms: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(max_ms);
    while queue.active_count() > 0 || queue.queued_count() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "Queue did not drain in {}ms (active={}, queued={})",
            max_ms,
            queue.active_count(),
            queue.queued_count()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn test_c3_1_global_and_per_server_concurrency_limits() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "srv-1", "app-a1", "app-a1", 4001).await;
    seed_server_and_app(&pool, "srv-1", "app-a2", "app-a2", 4002).await;
    seed_server_and_app(&pool, "srv-2", "app-b1", "app-b1", 4003).await;
    seed_server_and_app(&pool, "srv-2", "app-b2", "app-b2", 4004).await;
    seed_server_and_app(&pool, "srv-3", "app-c1", "app-c1", 4005).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 2,
        max_deploys_per_server: 1,
        max_queued_deploys: 6,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (st1, b1) = trigger_http(&app, &cookie, "app-a1").await;
    assert_eq!(st1, StatusCode::OK);
    let d_a1: Deployment = serde_json::from_str(&b1).unwrap();
    assert_eq!(d_a1.status, "building");

    // Same server srv-1: per-server limit = 1 forces a2 into queued!
    let (st2, b2) = trigger_http(&app, &cookie, "app-a2").await;
    assert_eq!(st2, StatusCode::OK);
    let d_a2: Deployment = serde_json::from_str(&b2).unwrap();
    assert_eq!(d_a2.status, "queued");

    // Different server srv-2 takes global slot #2 -> building
    let (st3, b3) = trigger_http(&app, &cookie, "app-b1").await;
    assert_eq!(st3, StatusCode::OK);
    let d_b1: Deployment = serde_json::from_str(&b3).unwrap();
    assert_eq!(d_b1.status, "building");

    // Remaining two go queued due to global limit = 2 and per-server limit
    let (st4, b4) = trigger_http(&app, &cookie, "app-b2").await;
    assert_eq!(st4, StatusCode::OK);
    let d_b2: Deployment = serde_json::from_str(&b4).unwrap();
    assert_eq!(d_b2.status, "queued");

    let (st5, b5) = trigger_http(&app, &cookie, "app-c1").await;
    assert_eq!(st5, StatusCode::OK);
    let d_c1: Deployment = serde_json::from_str(&b5).unwrap();
    assert_eq!(d_c1.status, "queued");

    wait_for_started_count(&exec, 2, 2000).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(queue.active_count(), 2);
    assert_eq!(queue.queued_count(), 3);
    assert!(exec.peak_in_flight() <= 2);
    assert!(!exec.has_started_ssh(&d_a2.id).await, "queued deploy must NOT start SSH");
    assert!(!exec.has_started_ssh(&d_b2.id).await, "queued deploy must NOT start SSH");
    assert!(!exec.has_started_ssh(&d_c1.id).await, "queued deploy must NOT start SSH");

    // Release barriers so all queued deploys promote and finish
    exec.set_hold(false);
    wait_for_idle_queue(&queue, 20000).await;

    assert!(exec.peak_in_flight() <= 2);
    assert_eq!(exec.current_in_flight(), 0);
    assert_eq!(queue.tracked_count().await, 0);

    for dep_id in [&d_a1.id, &d_a2.id, &d_b1.id, &d_b2.id, &d_c1.id] {
        let st: (String, Option<String>, String) = sqlx::query_as("SELECT status, CAST(finished_at AS TEXT), logs FROM deployments WHERE id = ?")
            .bind(dep_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(st.0, "success", "deploy {} should reach success (finished_at={:?}, logs={})", dep_id, st.1, st.2);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_2_queue_full_returns_429_and_no_ssh_or_db_mutation() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    for i in 1..=4 {
        seed_server_and_app(&pool, "c3t2-srv-1", &format!("c3t2-app-{}", i), &format!("c3t2-app-{}", i), 4100 + i).await;
    }

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 2,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (st1, _) = trigger_http(&app, &cookie, "c3t2-app-1").await;
    let (st2, _) = trigger_http(&app, &cookie, "c3t2-app-2").await;
    let (st3, _) = trigger_http(&app, &cookie, "c3t2-app-3").await;
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(st3, StatusCode::OK);

    // 4th deploy exceeds max_queued=2 -> 429 Too Many Requests
    let (st4, body4) = trigger_http(&app, &cookie, "c3t2-app-4").await;
    assert_eq!(st4, StatusCode::TOO_MANY_REQUESTS);
    assert!(body4.contains("queue_full"), "body: {}", body4);

    let app4_deps: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM deployments WHERE application_id = 'c3t2-app-4'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(app4_deps.0, 0, "rejected deploy must not insert DB row");

    let app4_st: (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = 'c3t2-app-4'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(app4_st.0, "idle");

    let q_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/deploy/queue-status")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(q_res.status(), StatusCode::OK);
    let q_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(q_res.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(q_json["active"], 1);
    assert_eq!(q_json["queued"], 2);
    assert_eq!(q_json["rejected_total"], 1);

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;
    let _ = std::fs::remove_dir_all(&dir);
}
#[tokio::test]
async fn test_c3_3_queued_deploy_stays_queued_in_db_with_zero_ssh_until_promoted() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t3-srv-1", "c3t3-app-1", "c3t3-app-1", 4201).await;
    seed_server_and_app(&pool, "c3t3-srv-1", "c3t3-app-2", "c3t3-app-2", 4202).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 2,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (_, b1) = trigger_http(&app, &cookie, "c3t3-app-1").await;
    let d1: Deployment = serde_json::from_str(&b1).unwrap();
    wait_for_started_count(&exec, 1, 2000).await;

    let (st2, b2) = trigger_http(&app, &cookie, "c3t3-app-2").await;
    assert_eq!(st2, StatusCode::OK);
    let d2: Deployment = serde_json::from_str(&b2).unwrap();
    assert_eq!(d2.status, "queued");

    tokio::time::sleep(Duration::from_millis(40)).await;
    let db_dep2: (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
        .bind(&d2.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let db_app2: (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = 'c3t3-app-2'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(db_dep2.0, "queued");
    assert_eq!(db_app2.0, "queued");
    assert!(!exec.has_started_ssh(&d2.id).await);
    assert!(exec.has_started_ssh(&d1.id).await);

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;
    assert!(exec.has_started_ssh(&d2.id).await, "promoted queued job must execute after slot frees");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_4_cancel_while_queued_frees_slot_and_stamps_finished_at() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t4-srv-1", "c3t4-app-1", "c3t4-app-1", 4301).await;
    seed_server_and_app(&pool, "c3t4-srv-1", "c3t4-app-2", "c3t4-app-2", 4302).await;
    seed_server_and_app(&pool, "c3t4-srv-1", "c3t4-app-3", "c3t4-app-3", 4303).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 1,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (_, _) = trigger_http(&app, &cookie, "c3t4-app-1").await;
    wait_for_started_count(&exec, 1, 2000).await;

    let (_, b2) = trigger_http(&app, &cookie, "c3t4-app-2").await;
    let d2: Deployment = serde_json::from_str(&b2).unwrap();
    assert_eq!(d2.status, "queued");

    let (cst, _) = cancel_http(&app, &cookie, &d2.id).await;
    assert_eq!(cst, StatusCode::OK);

    // Wait briefly for queued task to drop queue permit
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while queue.queued_count() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(queue.queued_count(), 0);

    let (st2, fin2): (String, Option<String>) =
        sqlx::query_as("SELECT status, finished_at FROM deployments WHERE id = ?")
            .bind(&d2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(st2, "cancelled");
    assert!(fin2.is_some(), "cancelled queued deploy must have finished_at");

    let app2_st: (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = 'c3t4-app-2'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(app2_st.0, "stopped");

    // Freed queue slot accepts app-3!
    let (st3, b3) = trigger_http(&app, &cookie, "c3t4-app-3").await;
    assert_eq!(st3, StatusCode::OK);
    let d3: Deployment = serde_json::from_str(&b3).unwrap();
    assert_eq!(d3.status, "queued");

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;

    assert!(!exec.has_started_ssh(&d2.id).await, "cancelled queued deploy must NEVER run SSH");
    assert!(exec.has_started_ssh(&d3.id).await);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_5_redeploy_same_app_while_queued_even_when_queue_full() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t5-srv-1", "c3t5-app-1", "c3t5-app-1", 4401).await;
    seed_server_and_app(&pool, "c3t5-srv-1", "c3t5-app-2", "c3t5-app-2", 4402).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 1,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (_, _) = trigger_http(&app, &cookie, "c3t5-app-1").await;
    wait_for_started_count(&exec, 1, 2000).await;

    let (st_old, b_old) = trigger_http(&app, &cookie, "c3t5-app-2").await;
    assert_eq!(st_old, StatusCode::OK);
    let d_old: Deployment = serde_json::from_str(&b_old).unwrap();
    assert_eq!(d_old.status, "queued");

    // Re-deploy app-2 while queue is full (occupied by d_old!)
    let (st_new, b_new) = trigger_http(&app, &cookie, "c3t5-app-2").await;
    assert_eq!(st_new, StatusCode::OK);
    let d_new: Deployment = serde_json::from_str(&b_new).unwrap();
    assert_ne!(d_new.id, d_old.id);
    assert_eq!(d_new.status, "queued");
    assert_eq!(queue.queued_count(), 1);

    let (old_st, old_fin): (String, Option<String>) =
        sqlx::query_as("SELECT status, finished_at FROM deployments WHERE id = ?")
            .bind(&d_old.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(old_st, "cancelled");
    assert!(old_fin.is_some());

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;

    assert!(!exec.has_started_ssh(&d_old.id).await, "superseded queued deploy must NOT start SSH");
    assert!(exec.has_started_ssh(&d_new.id).await, "replacement deploy must run");
    let new_st: (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
        .bind(&d_new.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(new_st.0, "success");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_6_autodeploy_skips_queued_and_preserves_commit_hash_on_queue_full() {
    let (pool, dir) = setup_isolated_db().await;
    seed_server_and_app(&pool, "c3t6-srv-1", "c3t6-app-1", "c3t6-app-1", 4501).await;
    seed_server_and_app(&pool, "c3t6-srv-1", "c3t6-app-2", "c3t6-app-2", 4502).await;
    seed_server_and_app(&pool, "c3t6-srv-1", "c3t6-app-3", "c3t6-app-3", 4503).await;

    sqlx::query("UPDATE applications SET last_commit_hash = 'old-sha-111' WHERE id = 'c3t6-app-3'")
        .execute(&pool)
        .await
        .unwrap();

    assert!(should_skip_autodeploy_status("queued"));
    assert!(should_skip_autodeploy_status("building"));
    assert!(should_skip_autodeploy_status("deploying"));
    assert!(!should_skip_autodeploy_status("running"));

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 1,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let exec_dyn: Arc<dyn CommandExecutor> = exec.clone();

    masterdeploy_rust::deploy::trigger_deployment_with_queue(
        pool.clone(),
        exec_dyn.clone(),
        queue.clone(),
        "c3t6-app-1".to_string(),
        false,
    )
    .await
    .unwrap();
    masterdeploy_rust::deploy::trigger_deployment_with_queue(
        pool.clone(),
        exec_dyn.clone(),
        queue.clone(),
        "c3t6-app-2".to_string(),
        false,
    )
    .await
    .unwrap();

    let app3: Application = sqlx::query_as("SELECT * FROM applications WHERE id = 'c3t6-app-3'")
        .fetch_one(&pool)
        .await
        .unwrap();

    let res = run_autodeploy_trigger(&pool, &exec_dyn, &queue, &app3, "deadbeef123456").await;
    assert!(matches!(res, Err(DeployTriggerError::QueueFull(_))));

    let sha_after_full: (Option<String>,) =
        sqlx::query_as("SELECT last_commit_hash FROM applications WHERE id = 'c3t6-app-3'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sha_after_full.0.as_deref(), Some("old-sha-111"));

    // Release active/queued deploys so slot frees up -> retry auto-deploy succeeds and updates commit hash
    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;

    let res2 = run_autodeploy_trigger(&pool, &exec_dyn, &queue, &app3, "deadbeef123456").await;
    assert!(res2.is_ok());
    // Wait for idle queue after retry auto-deploy (includes 4s Crash Guard)
    wait_for_idle_queue(&queue, 15000).await;

    let sha_after_ok: (Option<String>,) =
        sqlx::query_as("SELECT last_commit_hash FROM applications WHERE id = 'c3t6-app-3'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sha_after_ok.0.as_deref(), Some("deadbeef123456"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_7_delete_app_and_server_cancel_queued_and_active_deploys() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t7-srv-1", "c3t7-app-1", "c3t7-app-1", 4601).await;
    seed_server_and_app(&pool, "c3t7-srv-1", "c3t7-app-2", "c3t7-app-2", 4602).await;
    seed_server_and_app(&pool, "c3t7-srv-2", "c3t7-app-3", "c3t7-app-3", 4603).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 2,
        max_deploys_per_server: 1,
        max_queued_deploys: 4,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (_, _) = trigger_http(&app, &cookie, "c3t7-app-1").await; // active on srv-1
    let (_, b2) = trigger_http(&app, &cookie, "c3t7-app-2").await; // queued on srv-1
    let d2: Deployment = serde_json::from_str(&b2).unwrap();
    let (_, b3) = trigger_http(&app, &cookie, "c3t7-app-3").await; // active on srv-2
    let d3: Deployment = serde_json::from_str(&b3).unwrap();
    wait_for_started_count(&exec, 2, 2000).await;

    // Delete app-2 while queued -> cancels immediately & frees queued count
    let del_app = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/applications/c3t7-app-2")
                .header(header::COOKIE, &cookie)
                .header("x-md-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_app.status(), StatusCode::ACCEPTED);

    // Delete srv-2 while app-3 is active -> cancels active worker & evicts srv-2 record
    let del_srv = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/servers/c3t7-srv-2")
                .header(header::COOKIE, &cookie)
                .header("x-md-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_srv.status(), StatusCode::OK);

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;

    assert!(!exec.has_started_ssh(&d2.id).await, "deleted queued app must never run SSH");
    let _ = d3;
    assert_eq!(queue.tracked_count().await, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_8_worker_error_and_stale_deploy_ownership_protection() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t8-srv-1", "c3t8-app-1", "c3t8-app-1", 4701).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 2,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    // Pre-mark fail for a deployment after triggering? Better: trigger d1 on hold, then supersede with d2!
    let (_, b1) = trigger_http(&app, &cookie, "c3t8-app-1").await;
    let d1: Deployment = serde_json::from_str(&b1).unwrap();
    wait_for_started_count(&exec, 1, 2000).await;

    // Supersede d1 with d2 while d1 holds port check; d1 gets signalled cancelled, drops permit, d2 starts and succeeds
    let (st2, b2) = trigger_http(&app, &cookie, "c3t8-app-1").await;
    assert_eq!(st2, StatusCode::OK);
    let d2: Deployment = serde_json::from_str(&b2).unwrap();

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;

    let (app_st, cur_id): (String, Option<String>) =
        sqlx::query_as("SELECT status, current_deployment_id FROM applications WHERE id = 'c3t8-app-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cur_id.as_deref(), Some(d2.id.as_str()));
    assert_eq!(app_st, "running", "stale cancelled d1 must NOT overwrite d2's running state");

    // Verify failure path also releases all permits cleanly
    exec.fail_all_streams.store(true, Ordering::SeqCst);
    let (st3, b3) = trigger_http(&app, &cookie, "c3t8-app-1").await;
    assert_eq!(st3, StatusCode::OK);
    let d3: Deployment = serde_json::from_str(&b3).unwrap();
    // Wait for idle queue after retry auto-deploy (includes 4s Crash Guard)
    wait_for_idle_queue(&queue, 15000).await;

    let (d3_st, d3_fin): (String, Option<String>) =
        sqlx::query_as("SELECT status, finished_at FROM deployments WHERE id = ?")
            .bind(&d3.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(d3_st, "failed");
    assert!(d3_fin.is_some());
    assert_eq!(queue.active_count(), 0);
    assert_eq!(queue.queued_count(), 0);
    assert_eq!(queue.tracked_count().await, 0);

    // Slot is completely healthy after failure -> next deploy succeeds!
    exec.fail_all_streams.store(false, Ordering::SeqCst);
    let (st4, b4) = trigger_http(&app, &cookie, "c3t8-app-1").await;
    assert_eq!(st4, StatusCode::OK);
    let d4: Deployment = serde_json::from_str(&b4).unwrap();
    // Wait for idle queue after retry auto-deploy (includes 4s Crash Guard)
    wait_for_idle_queue(&queue, 15000).await;
    let (d4_st,): (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
        .bind(&d4.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(d4_st, "success");
    let _ = &d1;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_9_startup_recovery_clears_stuck_queued_building_deploying() {
    let (pool, dir) = setup_isolated_db().await;
    seed_server_and_app(&pool, "srv-1", "app-q", "app-q", 4801).await;
    seed_server_and_app(&pool, "srv-1", "app-b", "app-b", 4802).await;
    seed_server_and_app(&pool, "srv-1", "app-d", "app-d", 4803).await;
    seed_server_and_app(&pool, "srv-1", "app-ok", "app-ok", 4804).await;

    sqlx::query("UPDATE applications SET status = 'queued' WHERE id = 'app-q'").execute(&pool).await.unwrap();
    sqlx::query("UPDATE applications SET status = 'deploying' WHERE id = 'app-b'").execute(&pool).await.unwrap();
    sqlx::query("UPDATE applications SET status = 'deploying' WHERE id = 'app-d'").execute(&pool).await.unwrap();
    sqlx::query("UPDATE applications SET status = 'running' WHERE id = 'app-ok'").execute(&pool).await.unwrap();

    for (did, aid, st) in [
        ("dep-q", "app-q", "queued"),
        ("dep-b", "app-b", "building"),
        ("dep-d", "app-d", "deploying"),
    ] {
        sqlx::query("INSERT INTO deployments (id, application_id, status, logs, log_bytes, created_at) VALUES (?, ?, ?, 'init\n', 5, CURRENT_TIMESTAMP)")
            .bind(did)
            .bind(aid)
            .bind(st)
            .execute(&pool)
            .await
            .unwrap();
    }

    let recovered = recover_deployments_on_startup(&pool).await;
    assert_eq!(recovered, 3);

    for did in ["dep-q", "dep-b", "dep-d"] {
        let (st, fin, logs): (String, Option<String>, String) =
            sqlx::query_as("SELECT status, finished_at, logs FROM deployments WHERE id = ?")
                .bind(did)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(st, "failed");
        assert!(fin.is_some());
        assert!(logs.contains("[RECOVERY]"));
    }

    for aid in ["app-q", "app-b", "app-d"] {
        let (st,): (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = ?")
            .bind(aid)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(st, "stopped");
    }
    let (ok_st,): (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = 'app-ok'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ok_st, "running");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_10_queue_timeout_marks_failed_and_releases_slot() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t10-srv-1", "c3t10-app-1", "c3t10-app-1", 4901).await;
    seed_server_and_app(&pool, "c3t10-srv-1", "c3t10-app-2", "c3t10-app-2", 4902).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 2,
        queue_wait_timeout: Some(Duration::from_millis(90)),
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (_, _) = trigger_http(&app, &cookie, "c3t10-app-1").await;
    wait_for_started_count(&exec, 1, 2000).await;

    let (_, b2) = trigger_http(&app, &cookie, "c3t10-app-2").await;
    let d2: Deployment = serde_json::from_str(&b2).unwrap();
    assert_eq!(d2.status, "queued");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let dep_st: (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
            .bind(&d2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let app_st: (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = 'c3t10-app-2'")
            .fetch_one(&pool)
            .await
            .unwrap();
        if queue.queued_count() == 0 && dep_st.0 == "failed" && app_st.0 == "failed" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "queued timeout did not finalize cleanly (queued={}, dep={}, app={})",
            queue.queued_count(),
            dep_st.0,
            app_st.0
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let (st2, fin2, logs2): (String, Option<String>, String) =
        sqlx::query_as("SELECT status, finished_at, logs FROM deployments WHERE id = ?")
            .bind(&d2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(st2, "failed");
    assert!(fin2.is_some());
    assert!(logs2.contains("[TIMEOUT]"));
    assert!(!exec.has_started_ssh(&d2.id).await, "timed out queued job must never start SSH");

    let (app2_st,): (String,) = sqlx::query_as("SELECT status FROM applications WHERE id = 'c3t10-app-2'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(app2_st, "failed");

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_11_status_probe_never_overwrites_queued_auto_and_manual() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;

    // Seed remote server (non-local) + two apps: one already queued, one initially running for in-flight probe race
    sqlx::query(
        "INSERT INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_public) \
         VALUES ('c3t11-srv', 'Remote Probe Srv', '10.251.0.1', 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n', 'trusted', 'ssh-ed25519 AAAAtest')"
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) \
         VALUES ('c3t11-app-q', 'c3t11-app-q', 'https://github.com/example/demo.git', 'main', 5201, 'c3t11-srv', 'idle')"
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) \
         VALUES ('c3t11-app-hold', 'c3t11-app-hold', 'https://github.com/example/demo.git', 'main', 5202, 'c3t11-srv', 'idle')"
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) \
         VALUES ('c3t11-app-race', 'c3t11-app-race', 'https://github.com/example/demo.git', 'main', 5203, 'c3t11-srv', 'running')"
    )
    .execute(&pool)
    .await
    .unwrap();

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 4,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    // Occupy active slot with hold app, put c3t11-app-q into queued
    let (st_h, _) = trigger_http(&app, &cookie, "c3t11-app-hold").await;
    assert_eq!(st_h, StatusCode::OK);
    wait_for_started_count(&exec, 1, 2000).await;

    let (st_q, b_q) = trigger_http(&app, &cookie, "c3t11-app-q").await;
    assert_eq!(st_q, StatusCode::OK);
    let dep_q: Deployment = serde_json::from_str(&b_q).unwrap();
    assert_eq!(dep_q.status, "queued");

    let calls_before = exec.probe_ssh_calls.load(Ordering::SeqCst);

    // 1. Automatic status probe on GET /api/applications/:id when queued -> 0 SSH probes, stays queued
    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications/c3t11-app-q")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(get_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(get_json["status"].as_str(), Some("queued"));

    // 2. Manual refresh POST /api/applications/:id/refresh-status when queued -> 0 SSH probes, stays queued
    let ref_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/applications/c3t11-app-q/refresh-status")
                .header(header::COOKIE, &cookie)
                .header("x-md-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ref_resp.status(), StatusCode::OK);
    let ref_json: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(ref_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(ref_json["status"].as_str(), Some("queued"));

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        exec.probe_ssh_calls.load(Ordering::SeqCst),
        calls_before,
        "Auto & manual probes must NOT execute SSH when app is queued"
    );

    // 3. In-flight probe race: start probe while app is 'running', pause probe inside SSH,
    // move app into 'queued', then let probe finish with "false" (stopped) and verify 'queued' is NEVER overwritten!
    exec.hold_probe.store(true, Ordering::SeqCst);
    *exec.probe_output.lock().await = "false\n".to_string();

    let race_get = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications/c3t11-app-race")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(race_get.status(), StatusCode::OK);

    tokio::time::timeout(Duration::from_secs(2), exec.probe_entered_notify.notified())
        .await
        .expect("in-flight probe should enter SSH");

    // While probe is still in-flight, queue a deploy for c3t11-app-race
    let (st_r, b_r) = trigger_http(&app, &cookie, "c3t11-app-race").await;
    assert_eq!(st_r, StatusCode::OK);
    let dep_r: Deployment = serde_json::from_str(&b_r).unwrap();
    assert_eq!(dep_r.status, "queued");

    // Release probe -> it tries to write 'stopped' (false\n), must be rejected by generation + NOT IN ('building','deploying','queued')!
    exec.hold_probe.store(false, Ordering::SeqCst);
    exec.probe_release_notify.notify_waiters();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let (race_app_st,): (String,) =
        sqlx::query_as("SELECT status FROM applications WHERE id = 'c3t11-app-race'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(race_app_st, "queued", "In-flight status probe must NOT overwrite queued status");

    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_12_atomic_full_queue_replacement_prevents_rival_steal_and_preserves_on_failure() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t12-srv", "c3t12-hold", "c3t12-hold", 5301).await;
    seed_server_and_app(&pool, "c3t12-srv", "c3t12-owner", "c3t12-owner", 5302).await;
    for r in 0..8 {
        seed_server_and_app(
            &pool,
            "c3t12-srv",
            &format!("c3t12-rival-{}", r),
            &format!("c3t12-rival-{}", r),
            5310 + r,
        )
        .await;
    }

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 1,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    let (st_h, _) = trigger_http(&app, &cookie, "c3t12-hold").await;
    assert_eq!(st_h, StatusCode::OK);
    wait_for_started_count(&exec, 1, 2000).await;

    let (st_q1, b_q1) = trigger_http(&app, &cookie, "c3t12-owner").await;
    assert_eq!(st_q1, StatusCode::OK);
    let d_q1: Deployment = serde_json::from_str(&b_q1).unwrap();
    assert_eq!(d_q1.status, "queued");
    assert_eq!(queue.queued_count(), 1);

    // Part A: Burst 8 rival deploys concurrently while c3t12-owner re-deploys under full queue.
    // Atomic handoff MUST keep the slot on c3t12-owner; ZERO rivals may steal it!
    let mut futs = Vec::new();
    for r in 0..8 {
        let a = app.clone();
        let c = cookie.clone();
        futs.push(tokio::spawn(async move {
            trigger_http(&a, &c, &format!("c3t12-rival-{}", r)).await
        }));
    }
    let owner_fut = {
        let a = app.clone();
        let c = cookie.clone();
        tokio::spawn(async move { trigger_http(&a, &c, "c3t12-owner").await })
    };

    let (owner_st, owner_body) = owner_fut.await.unwrap();
    assert_eq!(owner_st, StatusCode::OK, "Same-app re-deploy must atomically replace queued slot: {}", owner_body);
    let d_q2: Deployment = serde_json::from_str(&owner_body).unwrap();
    assert_ne!(d_q2.id, d_q1.id);
    assert_eq!(d_q2.status, "queued");
    assert_eq!(queue.queued_count(), 1);

    for f in futs {
        let (rst, rbody) = f.await.unwrap();
        assert_eq!(rst, StatusCode::TOO_MANY_REQUESTS, "Rival must get 429, never steal slot: {}", rbody);
    }

    // Part B: If replacement request is rejected (invalid field in DB), existing queued job d_q2 MUST stay intact in queue!
    sqlx::query("UPDATE applications SET dockerfile_path = '; rm -rf /' WHERE id = 'c3t12-owner'")
        .execute(&pool)
        .await
        .unwrap();
    let (bad_st, _) = trigger_http(&app, &cookie, "c3t12-owner").await;
    assert_eq!(bad_st, StatusCode::INTERNAL_SERVER_ERROR);

    let (q2_st_still,): (String,) =
        sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
            .bind(&d_q2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(q2_st_still, "queued", "Rejected replacement must NOT destroy previous queued deploy");
    assert_eq!(queue.queued_count(), 1);

    // Fix dockerfile_path and release hold -> d_q2 promotes & completes cleanly!
    sqlx::query("UPDATE applications SET dockerfile_path = NULL WHERE id = 'c3t12-owner'")
        .execute(&pool)
        .await
        .unwrap();
    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;

    assert!(!exec.has_started_ssh(&d_q1.id).await, "replaced d_q1 must never start SSH");
    assert!(exec.has_started_ssh(&d_q2.id).await, "preserved d_q2 must complete");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_13_post_commit_before_worker_deletion_race_zero_ssh_and_zero_leaks() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t13-srv-1", "c3t13-app-1", "c3t13-app-1", 5401).await;
    seed_server_and_app(&pool, "c3t13-srv-2", "c3t13-app-2", "c3t13-app-2", 5402).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 2,
        max_deploys_per_server: 1,
        max_queued_deploys: 4,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(false));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    // Case A: Pause deploy right AFTER tx.commit() and BEFORE worker executes -> DELETE application
    exec.hold_post_commit.store(true, Ordering::SeqCst);
    let trig_a = {
        let a = app.clone();
        let c = cookie.clone();
        tokio::spawn(async move { trigger_http(&a, &c, "c3t13-app-1").await })
    };

    tokio::time::timeout(Duration::from_secs(2), exec.post_commit_entered_notify.notified())
        .await
        .expect("deploy should hit post-commit barrier");

    let del_app = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/applications/c3t13-app-1")
                .header(header::COOKIE, &cookie)
                .header("x-md-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_app.status(), StatusCode::ACCEPTED);

    exec.hold_post_commit.store(false, Ordering::SeqCst);
    exec.post_commit_release_notify.notify_waiters();
    let (st_a, b_a) = trig_a.await.unwrap();
    assert_eq!(st_a, StatusCode::OK);
    let dep_a: Deployment = serde_json::from_str(&b_a).unwrap();

    wait_for_idle_queue(&queue, 3000).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!exec.has_started_ssh(&dep_a.id).await, "deleted app post-commit must run ZERO SSH");
    assert_eq!(queue.tracked_count().await, 0);

    // Case B: Pause deploy right AFTER tx.commit() -> DELETE server
    exec.hold_post_commit.store(true, Ordering::SeqCst);
    let trig_b = {
        let a = app.clone();
        let c = cookie.clone();
        tokio::spawn(async move { trigger_http(&a, &c, "c3t13-app-2").await })
    };

    tokio::time::timeout(Duration::from_secs(2), exec.post_commit_entered_notify.notified())
        .await
        .expect("deploy B should hit post-commit barrier");

    let del_srv = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/servers/c3t13-srv-2")
                .header(header::COOKIE, &cookie)
                .header("x-md-csrf", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_srv.status(), StatusCode::OK);

    exec.hold_post_commit.store(false, Ordering::SeqCst);
    exec.post_commit_release_notify.notify_waiters();
    let (st_b, b_b) = trig_b.await.unwrap();
    assert_eq!(st_b, StatusCode::OK);
    let dep_b: Deployment = serde_json::from_str(&b_b).unwrap();

    wait_for_idle_queue(&queue, 3000).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!exec.has_started_ssh(&dep_b.id).await, "deleted server post-commit must run ZERO SSH");
    assert_eq!(queue.active_count(), 0);
    assert_eq!(queue.queued_count(), 0);
    assert_eq!(queue.tracked_count().await, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c3_14_post_slot_handoff_commit_failure_preserves_queued_job_even_under_promotion_race() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    seed_server_and_app(&pool, "c3t14-srv", "c3t14-hold", "c3t14-hold", 5501).await;
    seed_server_and_app(&pool, "c3t14-srv", "c3t14-owner", "c3t14-owner", 5502).await;

    let queue = Arc::new(DeployQueueManager::with_config(DeployQueueConfig {
        max_concurrent_deploys: 1,
        max_deploys_per_server: 1,
        max_queued_deploys: 1,
        queue_wait_timeout: None,
        max_tracked_servers: 32,
        entry_ttl: Duration::from_secs(60),
    }));
    let exec = Arc::new(QueueMockDeployExecutor::new(true));
    let app = create_app(AppState::new_with_deploy_queue(
        pool.clone(),
        exec.clone(),
        Arc::new(AuthConfig::new()),
        queue.clone(),
    ));

    // Part A: Failure strictly AFTER queue slot was extracted, while hold stays active
    let (st_h1, _) = trigger_http(&app, &cookie, "c3t14-hold").await;
    assert_eq!(st_h1, StatusCode::OK);
    wait_for_started_count(&exec, 1, 2000).await;

    let (st_q1, b_q1) = trigger_http(&app, &cookie, "c3t14-owner").await;
    assert_eq!(st_q1, StatusCode::OK);
    let d_q1: Deployment = serde_json::from_str(&b_q1).unwrap();
    assert_eq!(d_q1.status, "queued");
    assert_eq!(queue.queued_count(), 1);

    exec.hold_pre_commit_after_slot.store(true, Ordering::SeqCst);
    exec.fail_pre_commit_after_slot.store(true, Ordering::SeqCst);
    let rep_a = {
        let a = app.clone();
        let c = cookie.clone();
        tokio::spawn(async move { trigger_http(&a, &c, "c3t14-owner").await })
    };
    tokio::time::timeout(Duration::from_secs(2), exec.pre_commit_entered_notify.notified())
        .await
        .expect("replacement should extract slot and reach pre-commit hook");

    // Slot was temporarily taken, TX rolled back -> after failure, d_q1 must be intact!
    exec.hold_pre_commit_after_slot.store(false, Ordering::SeqCst);
    exec.pre_commit_release_notify.notify_waiters();
    let (rep_a_st, _) = rep_a.await.unwrap();
    assert_eq!(rep_a_st, StatusCode::INTERNAL_SERVER_ERROR);

    assert_eq!(queue.queued_count(), 1, "queued_count must be restored on post-slot commit failure");
    let (q1_st,): (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
        .bind(&d_q1.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(q1_st, "queued", "previous deploy must remain queued after replacement commit failure");

    // Release hold -> preserved d_q1 must promote and complete!
    exec.fail_pre_commit_after_slot.store(false, Ordering::SeqCst);
    exec.set_hold(false);
    wait_for_idle_queue(&queue, 15000).await;
    let (q1_fin_st,): (String,) = sqlx::query_as("SELECT status FROM deployments WHERE id = ?")
        .bind(&d_q1.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(q1_fin_st, "success");

    // Part B: Concurrent promotion race WHILE TakenQueuedSlot holds extracted permit & handoff_gate,
    // and active_permit drops BEFORE commit failure rolls back / drops TakenQueuedSlot.
    let active_permit = match queue.try_reserve_slot("c3t14-race-srv").await.unwrap() {
        masterdeploy_rust::deploy_queue::ReservedDeploySlot::Immediate { srv_permit, glob_permit } => {
            queue.make_active_permit(srv_permit, glob_permit)
        }
        _ => panic!("first slot must be Immediate"),
    };
    let (race_srv_sem, race_qguard) = match queue.try_reserve_slot("c3t14-race-srv").await.unwrap() {
        masterdeploy_rust::deploy_queue::ReservedDeploySlot::Queued { server_sem, queue_permit } => {
            (server_sem, queue.make_queued_guard(queue_permit))
        }
        _ => panic!("second slot must be Queued"),
    };
    let (race_reg_guard, race_cancel_rx) = queue
        .register_task(
            "dq-race",
            "c3t14-race-app",
            "c3t14-race-srv",
            Some((race_qguard.slot_handle(), race_qguard.handoff_gate(), race_srv_sem.clone())),
        )
        .await;
    assert_eq!(queue.active_count(), 1);
    assert_eq!(queue.queued_count(), 1);

    let q_for_promote = queue.clone();
    let cancel_for_promote = race_cancel_rx.clone();
    let promote_task = tokio::spawn(async move {
        let _rg = race_reg_guard;
        q_for_promote
            .wait_for_active_slot(race_srv_sem, race_qguard, cancel_for_promote)
            .await
    });

    let taken = queue
        .try_handoff_queued_slot("dq-race")
        .await
        .expect("must extract queued slot + handoff_gate");
    assert_eq!(queue.queued_count(), 0);

    // Free active slot WHILE TakenQueuedSlot holds handoff_gate!
    drop(active_permit);
    tokio::task::yield_now().await;
    assert_eq!(queue.active_count(), 0);
    // dq-race wakes on semaphores and parks on handoff_gate; it MUST NOT treat itself as transferred while taken is alive.
    assert!(!promote_task.is_finished(), "wait_for_active_slot must park on handoff_gate until commit/rollback finishes");
    assert!(!*race_cancel_rx.borrow(), "failed pre-commit handoff must NOT have signaled cancel");

    // Simulate pre-commit/SQL failure: drop `taken` without complete_after_commit
    drop(taken);

    let wait_res = tokio::time::timeout(Duration::from_secs(2), promote_task)
        .await
        .expect("dq-race should unblock from handoff_gate immediately after rollback")
        .unwrap();
    match wait_res {
        masterdeploy_rust::deploy_queue::WaitForSlotResult::Acquired(promoted_permit) => {
            assert_eq!(queue.active_count(), 1);
            assert_eq!(queue.queued_count(), 0);
            drop(promoted_permit);
        }
        other => panic!(
            "dq-race must reclaim permit and promote on rolled-back handoff, got {:?}",
            matches!(other, masterdeploy_rust::deploy_queue::WaitForSlotResult::Cancelled)
        ),
    }

    wait_for_idle_queue(&queue, 2000).await;
    assert_eq!(queue.active_count(), 0);
    assert_eq!(queue.queued_count(), 0);
    assert_eq!(queue.tracked_count().await, 0);

    let _ = std::fs::remove_dir_all(&dir);
}


