use async_trait::async_trait;
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use masterdeploy_rust::{
    auth::{self, AuthConfig},
    create_app,
    executor::CommandExecutor,
    models::Server,
    status_probe::{StatusProbeConfig, StatusProbeManager},
    AppState,
};
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, Mutex as AsyncMutex, Notify};
use tower::ServiceExt;
use uuid::Uuid;

static ENV_MUTEX: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn env_lock() -> &'static AsyncMutex<()> {
    ENV_MUTEX.get_or_init(|| AsyncMutex::new(()))
}

#[derive(Clone)]
#[allow(dead_code)]
enum MockSshOutcome {
    Ok(String),
    Fail(i32, String),
    Err(String),
}

struct ControllableProbeExecutor {
    calls_by_ip: Arc<AsyncMutex<HashMap<String, usize>>>,
    entered_by_ip: Arc<AsyncMutex<HashMap<String, usize>>>,
    completed_by_ip: Arc<AsyncMutex<HashMap<String, usize>>>,
    inspect_calls_by_ip: Arc<AsyncMutex<HashMap<String, usize>>>,
    total_ssh_calls: Arc<AtomicUsize>,
    in_flight_calls: Arc<AtomicUsize>,
    peak_in_flight: Arc<AtomicUsize>,
    delays_by_ip: Arc<AsyncMutex<HashMap<String, Duration>>>,
    outcomes_by_ip: Arc<AsyncMutex<HashMap<String, MockSshOutcome>>>,
    barrier_ips: Arc<AsyncMutex<HashSet<String>>>,
    entered_notify: Arc<Notify>,
    release_notify: Arc<Notify>,
    completed_notify: Arc<Notify>,
}

impl ControllableProbeExecutor {
    fn new() -> Self {
        Self {
            calls_by_ip: Arc::new(AsyncMutex::new(HashMap::new())),
            entered_by_ip: Arc::new(AsyncMutex::new(HashMap::new())),
            completed_by_ip: Arc::new(AsyncMutex::new(HashMap::new())),
            inspect_calls_by_ip: Arc::new(AsyncMutex::new(HashMap::new())),
            total_ssh_calls: Arc::new(AtomicUsize::new(0)),
            in_flight_calls: Arc::new(AtomicUsize::new(0)),
            peak_in_flight: Arc::new(AtomicUsize::new(0)),
            delays_by_ip: Arc::new(AsyncMutex::new(HashMap::new())),
            outcomes_by_ip: Arc::new(AsyncMutex::new(HashMap::new())),
            barrier_ips: Arc::new(AsyncMutex::new(HashSet::new())),
            entered_notify: Arc::new(Notify::new()),
            release_notify: Arc::new(Notify::new()),
            completed_notify: Arc::new(Notify::new()),
        }
    }

    async fn set_ip_behavior(&self, ip: &str, delay: Duration, outcome: MockSshOutcome) {
        self.delays_by_ip.lock().await.insert(ip.to_string(), delay);
        self.outcomes_by_ip.lock().await.insert(ip.to_string(), outcome);
    }

    async fn set_barrier_ip(&self, ip: Option<&str>) {
        let mut set = self.barrier_ips.lock().await;
        set.clear();
        if let Some(target) = ip {
            set.insert(target.to_string());
        } else {
            drop(set);
            self.release_notify.notify_waiters();
        }
    }

    async fn add_barrier_ip(&self, ip: &str) {
        self.barrier_ips.lock().await.insert(ip.to_string());
    }

    async fn release_barrier_ip(&self, ip: &str) {
        self.barrier_ips.lock().await.remove(ip);
        self.release_notify.notify_waiters();
    }

    async fn wait_entered_ip(&self, ip: &str, min_count: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let fut = self.entered_notify.notified();
            if *self.entered_by_ip.lock().await.get(ip).unwrap_or(&0) >= min_count {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Timed out waiting for IP {} to enter SSH (wanted >= {})",
                ip,
                min_count
            );
            tokio::select! {
                _ = fut => {},
                _ = tokio::time::sleep(Duration::from_millis(10)) => {},
            }
        }
    }

    async fn wait_completed_ip(&self, ip: &str, min_count: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let fut = self.completed_notify.notified();
            if *self.completed_by_ip.lock().await.get(ip).unwrap_or(&0) >= min_count {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Timed out waiting for IP {} to complete SSH (wanted >= {})",
                ip,
                min_count
            );
            tokio::select! {
                _ = fut => {},
                _ = tokio::time::sleep(Duration::from_millis(10)) => {},
            }
        }
    }

    async fn calls_for_ip(&self, ip: &str) -> usize {
        *self.calls_by_ip.lock().await.get(ip).unwrap_or(&0)
    }

    async fn inspect_calls_for_ip(&self, ip: &str) -> usize {
        *self.inspect_calls_by_ip.lock().await.get(ip).unwrap_or(&0)
    }

    fn total_calls(&self) -> usize {
        self.total_ssh_calls.load(Ordering::SeqCst)
    }
}

async fn wait_until<F, Fut>(max_ms: u64, desc: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_millis(max_ms);
    while !cond().await {
        assert!(tokio::time::Instant::now() < deadline, "Condition timed out after {}ms: {}", max_ms, desc);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[async_trait]
impl CommandExecutor for ControllableProbeExecutor {
    async fn run_local(&self, _program: &str, _args: &[&str]) -> Result<(i32, String, String), String> {
        Ok((0, "true\n".to_string(), String::new()))
    }

    async fn run_local_shell(&self, _command: &str, _timeout: Duration) -> Result<(i32, String, String), String> {
        Ok((0, "true\n".to_string(), String::new()))
    }

    async fn run_ssh(&self, server: &Server, _key_path: &str, _command: &str) -> Result<(i32, String, String), String> {
        self.run_ssh_checked(server, _key_path, _command, Duration::from_secs(10), None).await
    }

    async fn run_ssh_checked(
        &self,
        server: &Server,
        _key_path: &str,
        _command: &str,
        timeout: Duration,
        _db: Option<&SqlitePool>,
    ) -> Result<(i32, String, String), String> {
        self.total_ssh_calls.fetch_add(1, Ordering::SeqCst);
        {
            let mut map = self.calls_by_ip.lock().await;
            *map.entry(server.ip.clone()).or_insert(0) += 1;
        }
        if _command.contains("docker inspect") {
            let mut map = self.inspect_calls_by_ip.lock().await;
            *map.entry(server.ip.clone()).or_insert(0) += 1;
        }

        let cur = self.in_flight_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let mut prev = self.peak_in_flight.load(Ordering::SeqCst);
        while cur > prev {
            match self.peak_in_flight.compare_exchange_weak(prev, cur, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }

        struct DropGuard(Arc<AtomicUsize>);
        impl Drop for DropGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _guard = DropGuard(self.in_flight_calls.clone());

        {
            let mut map = self.entered_by_ip.lock().await;
            *map.entry(server.ip.clone()).or_insert(0) += 1;
            self.entered_notify.notify_waiters();
        }

        loop {
            let fut = self.release_notify.notified();
            if !self.barrier_ips.lock().await.contains(&server.ip) {
                break;
            }
            tokio::select! {
                _ = fut => {},
                _ = tokio::time::sleep(Duration::from_millis(10)) => {},
            }
        }

        let delay = self
            .delays_by_ip
            .lock()
            .await
            .get(&server.ip)
            .cloned()
            .unwrap_or(Duration::from_millis(0));
        let outcome = self
            .outcomes_by_ip
            .lock()
            .await
            .get(&server.ip)
            .cloned()
            .unwrap_or_else(|| MockSshOutcome::Ok("true\n".to_string()));

        let work = async {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            match outcome {
                MockSshOutcome::Ok(out) => Ok((0, out, String::new())),
                MockSshOutcome::Fail(code, err) => Ok((code, String::new(), err)),
                MockSshOutcome::Err(e) => Err(e),
            }
        };

        let out_res = match tokio::time::timeout(timeout, work).await {
            Ok(res) => res,
            Err(_) => Err(format!("SSH/proses zaman aşımına düşdü ({}ms)", timeout.as_millis())),
        };
        {
            let mut map = self.completed_by_ip.lock().await;
            *map.entry(server.ip.clone()).or_insert(0) += 1;
            self.completed_notify.notify_waiters();
        }
        out_res
    }

    async fn run_ssh_stream(
        &self,
        _server: &Server,
        _key_path: &str,
        _command: &str,
        _logs: Arc<tokio::sync::Mutex<String>>,
        _deploy_id: &str,
        _db: Option<SqlitePool>,
    ) -> Result<bool, String> {
        Ok(true)
    }

    async fn run_git_ls_remote(&self, _repo_url: &str, _branch: &str) -> Result<String, String> {
        Ok("deadbeef123456".to_string())
    }

    async fn signal_cancellation(&self, _deploy_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn register_deployment(&self, _deploy_id: &str) -> broadcast::Receiver<()> {
        let (_tx, rx) = broadcast::channel(4);
        rx
    }

    async fn unregister_deployment(&self, _deploy_id: &str) {}
}

async fn setup_isolated_db() -> (SqlitePool, PathBuf) {
    let dir = std::env::temp_dir().join(format!("md_pcb2_{}", Uuid::new_v4()));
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

async fn seed_remote_server_and_app(pool: &SqlitePool, srv_id: &str, ip: &str, app_id: &str, app_name: &str, status: &str) {
    sqlx::query(
        "INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_public) \
         VALUES (?, ?, ?, 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n', 'trusted', 'ssh-ed25519 AAAAtest')"
    )
    .bind(srv_id)
    .bind(format!("srv-{}", srv_id))
    .bind(ip)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO applications (id, name, repo_url, branch, port, server_id, status) \
         VALUES (?, ?, 'https://github.com/org/repo.git', 'main', 3800, ?, ?)"
    )
    .bind(app_id)
    .bind(app_name)
    .bind(srv_id)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn test_c2_1_unreachable_and_timeout_never_block_get_and_preserve_app_status() {
    let (pool, dir) = setup_isolated_db().await;
    seed_remote_server_and_app(&pool, "srv-unreach", "10.254.0.1", "app-u1", "unreach-app", "running").await;
    let cookie = create_admin_cookie(&pool).await;

    let exec = Arc::new(ControllableProbeExecutor::new());
    // 2s gecikmə probe_timeout (200ms)-u aşacaq və timeout verəcək
    exec.set_ip_behavior("10.254.0.1", Duration::from_secs(2), MockSshOutcome::Ok("true\n".into())).await;

    let mut cfg = StatusProbeConfig::from_env();
    cfg.probe_timeout = Duration::from_millis(200);
    cfg.backoff_base_ms = 5_000;
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));

    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    let t0 = Instant::now();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications/app-u1")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(elapsed_ms < 150, "GET /api/applications/:id must not block on remote SSH (took {}ms)", elapsed_ms);

    let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["status"].as_str(), Some("running"));
    assert_eq!(body["status_checking"].as_bool(), Some(true));
    assert_eq!(body["runtime_freshness"].as_str(), Some("checking"));

    // Probe timeout-unun bitməsini hadisə əsaslı gözləyirik
    exec.wait_completed_ip("10.254.0.1", 1).await;
    wait_until(3000, "probe_mgr in_flight drains after timeout", || async {
        probe_mgr.in_flight_count().await == 0
    })
    .await;

    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications/app-u1")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body2: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        body2["status"].as_str(),
        Some("running"),
        "Unreachable/timeout must NEVER overwrite running status to stopped! Got: {}",
        body2
    );
    assert_eq!(body2["runtime_status"].as_str(), Some("unreachable"));
    assert_eq!(body2["runtime_freshness"].as_str(), Some("unreachable"));
    assert!(body2["runtime_error"].as_str().unwrap_or("").contains("zaman aşımına"));
    assert!(!body2["runtime_checked_at"].is_null());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_2_parallel_requests_coalesce_and_respect_concurrency_limits() {
    let (pool, dir) = setup_isolated_db().await;
    seed_remote_server_and_app(&pool, "srv-coal", "10.254.0.2", "app-coal", "coal-app", "running").await;
    for i in 0..6 {
        let sid = format!("srv-lim-{}", i);
        let aid = format!("app-lim-{}", i);
        let ip = format!("10.254.1.{}", i + 1);
        seed_remote_server_and_app(&pool, &sid, &ip, &aid, &format!("lim-app-{}", i), "stopped").await;
    }
    let cookie = create_admin_cookie(&pool).await;

    let exec = Arc::new(ControllableProbeExecutor::new());
    exec.set_ip_behavior("10.254.0.2", Duration::from_millis(180), MockSshOutcome::Ok("true\n".into())).await;
    for i in 1..=6 {
        exec.set_ip_behavior(&format!("10.254.1.{}", i), Duration::from_millis(150), MockSshOutcome::Ok("true\n".into())).await;
    }

    let mut cfg = StatusProbeConfig::from_env();
    cfg.max_concurrent_probes = 2;
    cfg.max_probes_per_server = 2;
    cfg.probe_timeout = Duration::from_secs(3);
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));

    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    // 1. Eyni tətbiqə 10 paralel GET + 4 paralel POST refresh-status -> hamısı 1 SSH probe-a birləşməlidir
    let mut handles = Vec::new();
    for i in 0..14 {
        let app_c = app.clone();
        let ck = cookie.clone();
        handles.push(tokio::spawn(async move {
            let (method, uri) = if i < 10 {
                (Method::GET, "/api/applications/app-coal")
            } else {
                (Method::POST, "/api/applications/app-coal/refresh-status")
            };
            let mut b = Request::builder().method(method).uri(uri).header(header::COOKIE, &ck);
            if i >= 10 {
                b = b.header("X-MD-CSRF", "1");
            }
            let r = app_c.oneshot(b.body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(
        exec.calls_for_ip("10.254.0.2").await,
        1,
        "Parallel GET and refresh-status for the same app MUST coalesce into 1 SSH call"
    );

    // 2. 6 müxtəlif tətbiq/server üçün paralel refresh-status -> max_concurrent_probes = 2 həddini aşmamalıdır
    let mut lim_handles = Vec::new();
    for i in 0..6 {
        let app_c = app.clone();
        let ck = cookie.clone();
        lim_handles.push(tokio::spawn(async move {
            let r = app_c
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(format!("/api/applications/app-lim-{}/refresh-status", i))
                        .header(header::COOKIE, &ck)
                        .header("X-MD-CSRF", "1")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }));
    }
    for h in lim_handles {
        h.await.unwrap();
    }
    assert!(
        probe_mgr.peak_concurrent_probes() <= 2 && exec.peak_in_flight.load(Ordering::SeqCst) <= 2,
        "Concurrent SSH probes must stay <= 2 (got manager={}, exec={})",
        probe_mgr.peak_concurrent_probes(),
        exec.peak_in_flight.load(Ordering::SeqCst)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_3_stale_probe_does_not_overwrite_newer_deploy_ownership() {
    let (pool, dir) = setup_isolated_db().await;
    seed_remote_server_and_app(&pool, "srv-own", "10.254.0.3", "app-own", "own-app", "running").await;
    let cookie = create_admin_cookie(&pool).await;

    let exec = Arc::new(ControllableProbeExecutor::new());
    // Köhnə probe container-in 'false' (stopped) olduğunu deyəcək, lakin barrier-də saxlanacaq
    exec.set_ip_behavior("10.254.0.3", Duration::from_millis(10), MockSshOutcome::Ok("false\n".into())).await;
    exec.set_barrier_ip(Some("10.254.0.3")).await;

    let probe_mgr = Arc::new(StatusProbeManager::new());
    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    let app_c = app.clone();
    let ck_c = cookie.clone();
    let refresh_task = tokio::spawn(async move {
        app_c
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/applications/app-own/refresh-status")
                    .header(header::COOKIE, &ck_c)
                    .header("X-MD-CSRF", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    });

    // Köhnə probe SSH icra nöqtəsinə çatana qədər hadisə əsaslı gözlə
    exec.wait_entered_ip("10.254.0.3", 1).await;

    // İndi yeni deploy başlayır: deploy_generation 0 -> 1, status -> 'deploying'
    sqlx::query("UPDATE applications SET status = 'deploying', deploy_generation = COALESCE(deploy_generation, 0) + 1 WHERE id = 'app-own'")
        .execute(&pool)
        .await
        .unwrap();

    // Köhnə probe-u buraxırıq (`false` nəticəsi ilə qayıdır)
    exec.set_barrier_ip(None).await;
    exec.release_notify.notify_waiters();

    let resp = refresh_task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["status"].as_str(), Some("deploying"), "Stale probe MUST NOT overwrite newer deploying status");
    assert_eq!(body["deploy_generation"].as_i64(), Some(1));

    // Hətta deploy bitib 'running' (generation = 1) olduqda belə DB-də əvvəlki generation-a aid yazı yoxdur
    let db_status: (String, i64) = sqlx::query_as("SELECT status, deploy_generation FROM applications WHERE id = 'app-own'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(db_status.0, "deploying");
    assert_eq!(db_status.1, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_4_bounded_backoff_and_manual_refresh_bypass() {
    let (pool, dir) = setup_isolated_db().await;
    seed_remote_server_and_app(&pool, "srv-bo", "10.254.0.4", "app-bo", "bo-app", "running").await;
    let cookie = create_admin_cookie(&pool).await;

    let exec = Arc::new(ControllableProbeExecutor::new());
    exec.set_ip_behavior("10.254.0.4", Duration::from_millis(5), MockSshOutcome::Err("Connection refused".into())).await;

    let mut cfg = StatusProbeConfig::from_env();
    cfg.backoff_base_ms = 2_000;
    cfg.backoff_cap_ms = 4_000;
    cfg.probe_timeout = Duration::from_secs(2);
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));

    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    // 1. İlk GET background probe tətikləyir -> tamamlanmasını hadisə ilə gözləyirik
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications/app-bo")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    exec.wait_completed_ip("10.254.0.4", 1).await;
    wait_until(2000, "backoff probe cleanup finishes", || async {
        probe_mgr.in_flight_count().await == 0
    })
    .await;
    assert_eq!(exec.total_calls(), 1);

    // 2. Backoff müddətində (2s) 5 ədəd GET -> yeni SSH açılmamalıdır!
    for _ in 0..5 {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/applications/app-bo")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let b: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 64 * 1024).await.unwrap()).unwrap();
        assert_eq!(b["consecutive_probe_failures"].as_i64(), Some(1));
        assert!(!b["probe_backoff_until"].is_null());
        assert_eq!(b["status"].as_str(), Some("running"));
    }
    assert_eq!(exec.total_calls(), 1, "Backoff must suppress repeated automatic GET SSH probes");

    // 3. İstifadəçi manual refresh edir -> backoff bypass edilir və 2-ci SSH cəhdi işləyir
    let r_ref = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/applications/app-bo/refresh-status")
                .header(header::COOKIE, &cookie)
                .header("X-MD-CSRF", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_ref.status(), StatusCode::OK);
    let b_ref: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r_ref.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(exec.total_calls(), 2, "Manual refresh-status must bypass backoff");
    assert_eq!(b_ref["consecutive_probe_failures"].as_i64(), Some(2));
    assert_eq!(b_ref["runtime_freshness"].as_str(), Some("unreachable"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_5_bounded_cache_eviction_and_deleted_app_cleanup() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    let exec = Arc::new(ControllableProbeExecutor::new());

    for i in 0..8 {
        let sid = format!("srv-ev-{}", i);
        let aid = format!("app-ev-{}", i);
        let ip = format!("10.254.2.{}", i + 1);
        seed_remote_server_and_app(&pool, &sid, &ip, &aid, &format!("ev-app-{}", i), "stopped").await;
        exec.set_ip_behavior(&ip, Duration::from_millis(5), MockSshOutcome::Ok("true\n".into())).await;
    }

    let mut cfg = StatusProbeConfig::from_env();
    cfg.max_tracked_apps = 3;
    cfg.max_tracked_servers = 2;
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));

    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    for i in 0..8 {
        let r = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/applications/app-ev-{}/refresh-status", i))
                    .header(header::COOKIE, &cookie)
                    .header("X-MD-CSRF", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    assert!(
        probe_mgr.tracked_app_count().await <= 3,
        "App cache must remain bounded <= 3 (got {})",
        probe_mgr.tracked_app_count().await
    );
    assert!(
        probe_mgr.tracked_server_count().await <= 2,
        "Server cache must remain bounded <= 2 (got {})",
        probe_mgr.tracked_server_count().await
    );

    // Tətbiq silinərkən in-flight probe varsa belə DB və cache təmiz qalmalıdır
    seed_remote_server_and_app(&pool, "srv-del", "10.254.9.9", "app-del", "del-app", "running").await;
    exec.set_ip_behavior("10.254.9.9", Duration::from_millis(5), MockSshOutcome::Ok("false\n".into())).await;
    exec.add_barrier_ip("10.254.9.9").await;

    let app_c = app.clone();
    let ck_c = cookie.clone();
    let probe_task = tokio::spawn(async move {
        app_c
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/applications/app-del/refresh-status")
                    .header(header::COOKIE, &ck_c)
                    .header("X-MD-CSRF", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    exec.wait_entered_ip("10.254.9.9", 1).await;

    let del_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/applications/app-del")
                .header(header::COOKIE, &cookie)
                .header("X-MD-CSRF", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_res.status(), StatusCode::ACCEPTED);

    exec.release_barrier_ip("10.254.9.9").await;
    let probe_resp = probe_task.await.unwrap();
    assert_eq!(probe_resp.status(), StatusCode::NOT_FOUND);

    wait_until(2000, "remote async delete finishes DB cleanup", || async {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM applications WHERE id = 'app-del'")
            .fetch_one(&pool)
            .await
            .unwrap();
        count == 0
    })
    .await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_6_manual_refresh_updates_fresh_running_and_stopped_states() {
    let (pool, dir) = setup_isolated_db().await;
    seed_remote_server_and_app(&pool, "srv-ok", "10.254.0.5", "app-ok", "ok-app", "stopped").await;
    let cookie = create_admin_cookie(&pool).await;

    let exec = Arc::new(ControllableProbeExecutor::new());
    exec.set_ip_behavior("10.254.0.5", Duration::from_millis(5), MockSshOutcome::Ok("true\n".into())).await;

    let state = AppState::new_with_executor(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()));
    let app = create_app(state);

    // 1. Refresh running təsdiqləyir -> freshness = 'fresh'
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/applications/app-ok/refresh-status")
                .header(header::COOKIE, &cookie)
                .header("X-MD-CSRF", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b1: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b1["status"].as_str(), Some("running"));
    assert_eq!(b1["runtime_status"].as_str(), Some("running"));
    assert_eq!(b1["runtime_freshness"].as_str(), Some("fresh"));
    assert!(b1["runtime_error"].is_null());
    assert_eq!(exec.total_calls(), 1);

    // 2. Fresh TTL daxilində növbəti GET əlavə SSH çağırmır
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/applications/app-ok")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b2: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b2["runtime_freshness"].as_str(), Some("fresh"));
    assert_eq!(exec.total_calls(), 1);

    // 3. Faktiki docker inspect 'false' (exit 0) qaytardıqda isə stopped yenilənir
    exec.set_ip_behavior("10.254.0.5", Duration::from_millis(5), MockSshOutcome::Ok("false\n".into())).await;
    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/applications/app-ok/refresh-status")
                .header(header::COOKIE, &cookie)
                .header("X-MD-CSRF", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let b3: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r3.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b3["status"].as_str(), Some("stopped"));
    assert_eq!(b3["runtime_status"].as_str(), Some("stopped"));
    assert_eq!(b3["runtime_freshness"].as_str(), Some("fresh"));

    exec.set_ip_behavior("10.254.0.5", Duration::from_millis(5), MockSshOutcome::Ok("restarting\n".into())).await;
    let res = app.oneshot(
        Request::builder()
            .method(Method::POST)
            .uri("/api/applications/app-ok/refresh-status")
            .header(header::COOKIE, &cookie)
            .header("X-MD-CSRF", "1")
            .body(Body::empty()).unwrap()
    ).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["status"], "restarting");
    assert_eq!(body["runtime_status"], "restarting");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_7_bounded_queue_rejects_excess_spawns_with_busy_deferred_and_preserves_coalescing() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    let exec = Arc::new(ControllableProbeExecutor::new());

    // 14 fərqli server və tətbiq toxumlayırıq
    for i in 0..14 {
        let sid = format!("srv-qb-{}", i);
        let aid = format!("app-qb-{}", i);
        let ip = format!("10.253.0.{}", i + 1);
        seed_remote_server_and_app(&pool, &sid, &ip, &aid, &format!("qb-app-{}", i), "running").await;
        exec.set_ip_behavior(&ip, Duration::from_millis(20), MockSshOutcome::Ok("true\n".into())).await;
    }

    // Aktiv 2, növbə 2 => cəmi maksimum 4 spawned task ola bilər!
    let mut cfg = StatusProbeConfig::from_env();
    cfg.max_concurrent_probes = 2;
    cfg.max_probes_per_server = 2;
    cfg.max_queued_probes = 2;
    cfg.queue_wait_timeout = Duration::from_secs(5);
    cfg.probe_timeout = Duration::from_secs(5);
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));

    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    // 0 və 1-ci serverləri barrier ilə SSH icrasında saxlayırıq (aktiv 2/2 dolur)
    exec.add_barrier_ip("10.253.0.1").await;
    exec.add_barrier_ip("10.253.0.2").await;
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-qb-0").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.0.1", 1).await;

    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-qb-1").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.0.2", 1).await;

    assert_eq!(probe_mgr.active_probes_count(), 2);

    // 2 və 3 növbə slotlarını doldurur (queued 2/2)
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-qb-2").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-qb-3").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    wait_until(2000, "2 queued probes enter queue", || async {
        probe_mgr.queued_probes_count() == 2 && probe_mgr.spawned_tasks_count() == 4
    })
    .await;
    assert_eq!(probe_mgr.queued_probes_count(), 2);
    assert_eq!(probe_mgr.spawned_tasks_count(), 4);

    // Artıq aktiv (app-qb-0) üçün coalescing HƏLƏ DƏ İŞLƏMƏLİDİR (busy verməməli, checking qaytarmalıdır)
    for _ in 0..4 {
        let rc = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-qb-0").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
        let bc: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(rc.into_body(), 64 * 1024).await.unwrap()).unwrap();
        assert_eq!(bc["runtime_freshness"].as_str(), Some("checking"));
        assert_eq!(bc["status_checking"].as_bool(), Some(true));
    }
    assert_eq!(probe_mgr.spawned_tasks_count(), 4, "Coalesced GET must not create extra spawn");

    // Tutumdan artıq 10 fərqli tətbiq (4..13) dərhal busy/deferred almalıdır və tokio::spawn YARANMAMALIDIR
    for i in 4..14 {
        let r = app.clone().oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/applications/app-qb-{}", i))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        ).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let b: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 64 * 1024).await.unwrap()).unwrap();
        assert_eq!(b["runtime_freshness"].as_str(), Some("busy"));
        assert_eq!(b["probe_deferred"].as_bool(), Some(true));
        assert_eq!(b["probe_defer_reason"].as_str(), Some("queue_full"));
        assert_eq!(b["status_checking"].as_bool(), Some(false));
    }

    assert_eq!(probe_mgr.spawned_tasks_count(), 4, "Queue full must strictly reject extra tokio::spawn calls");
    assert_eq!(probe_mgr.rejected_busy_count(), 10);
    assert!(probe_mgr.peak_queued_probes() <= 2);
    assert!(probe_mgr.peak_concurrent_probes() <= 2);

    // Barrieri buraxıb təmizlənməni hadisə/şərt əsaslı gözləyirik
    exec.release_barrier_ip("10.253.0.1").await;
    exec.release_barrier_ip("10.253.0.2").await;
    wait_until(3000, "all bounded queue probes drain cleanly", || async {
        probe_mgr.in_flight_count().await == 0
            && probe_mgr.queued_probes_count() == 0
            && probe_mgr.active_probes_count() == 0
    })
    .await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_8_same_server_long_probes_queue_wait_timeout_and_manual_refresh_busy_state() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    let exec = Arc::new(ControllableProbeExecutor::new());

    seed_remote_server_and_app(&pool, "srv-same", "10.253.1.1", "app-s1", "s1", "running").await;
    seed_remote_server_and_app(&pool, "srv-same", "10.253.1.1", "app-s2", "s2", "running").await;
    seed_remote_server_and_app(&pool, "srv-same", "10.253.1.1", "app-s3", "s3", "running").await;
    seed_remote_server_and_app(&pool, "srv-other", "10.253.1.2", "app-other", "other", "stopped").await;

    exec.set_ip_behavior("10.253.1.1", Duration::from_millis(10), MockSshOutcome::Ok("true\n".into())).await;
    exec.set_ip_behavior("10.253.1.2", Duration::from_millis(10), MockSshOutcome::Ok("true\n".into())).await;

    let mut cfg = StatusProbeConfig::from_env();
    cfg.max_concurrent_probes = 4;
    cfg.max_probes_per_server = 1;
    cfg.max_queued_probes = 4;
    cfg.queue_wait_timeout = Duration::from_millis(180);
    cfg.refresh_wait_timeout = Duration::from_millis(90); // 1-ci app-s2 checking_timeout göstərəcək
    cfg.probe_timeout = Duration::from_secs(3);
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));

    let state = AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone());
    let app = create_app(state);

    // 1. app-s1 srv-same üzərində barrier tutur (per_server = 1 tam dolur)
    exec.add_barrier_ip("10.253.1.1").await;
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-s1").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.1.1", 1).await;

    // 2. app-s2 manual refresh edir; refresh_wait_timeout (90ms) bitəndə hələ növbədədir -> checking_timeout + status_checking=true
    let r2 = app.clone().oneshot(
        Request::builder().method(Method::POST).uri("/api/applications/app-s2/refresh-status").header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()
    ).await.unwrap();
    let b2: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b2["runtime_freshness"].as_str(), Some("checking"));
    assert_eq!(b2["status_checking"].as_bool(), Some(true));
    assert_eq!(b2["probe_deferred"].as_bool(), Some(true));
    assert_eq!(b2["probe_defer_reason"].as_str(), Some("checking_timeout"));

    // Başqa serverdəki app-other bloklanmadan dərhal işləməlidir!
    let r_other = app.clone().oneshot(
        Request::builder().method(Method::POST).uri("/api/applications/app-other/refresh-status").header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()
    ).await.unwrap();
    let b_other: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r_other.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b_other["runtime_freshness"].as_str(), Some("fresh"));
    assert_eq!(b_other["status"].as_str(), Some("running"));

    // app-s2-nin queue_wait_timeout (180ms) bitəndə növbədən təmiz çıxmalıdır (app-s1 hələ barrierdədir)
    wait_until(2000, "queued probe exits after queue_wait_timeout", || async {
        probe_mgr.queued_probes_count() == 0
    })
    .await;

    exec.release_barrier_ip("10.253.1.1").await;
    wait_until(2000, "app-s1 probe finishes cleanly", || async {
        probe_mgr.in_flight_count().await == 0
    })
    .await;

    // 3. queue_wait_timeout < refresh_wait_timeout konfiqurasiyasında manual refresh -> explicit busy / queue_timeout
    let mut cfg2 = StatusProbeConfig::from_env();
    cfg2.max_concurrent_probes = 4;
    cfg2.max_probes_per_server = 1;
    cfg2.max_queued_probes = 4;
    cfg2.queue_wait_timeout = Duration::from_millis(80);
    cfg2.refresh_wait_timeout = Duration::from_millis(400);
    let mgr2 = Arc::new(StatusProbeManager::with_config(cfg2));
    let exec2 = Arc::new(ControllableProbeExecutor::new());
    exec2.set_ip_behavior("10.253.1.1", Duration::from_millis(10), MockSshOutcome::Ok("true\n".into())).await;
    exec2.add_barrier_ip("10.253.1.1").await;
    sqlx::query("UPDATE applications SET runtime_checked_at = NULL, runtime_status = NULL WHERE id = 'app-s1'")
        .execute(&pool)
        .await
        .unwrap();
    let app2 = create_app(AppState::new_with_probe_manager(pool.clone(), exec2.clone(), Arc::new(AuthConfig::default()), mgr2.clone()));

    let _ = app2.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-s1").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec2.wait_entered_ip("10.253.1.1", 1).await;

    let r3 = app2.clone().oneshot(
        Request::builder().method(Method::POST).uri("/api/applications/app-s3/refresh-status").header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()
    ).await.unwrap();
    let b3: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(r3.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(b3["runtime_freshness"].as_str(), Some("busy"));
    assert_eq!(b3["probe_deferred"].as_bool(), Some(true));
    assert_eq!(b3["probe_defer_reason"].as_str(), Some("queue_timeout"));
    assert_eq!(b3["status"].as_str(), Some("running"), "Queue timeout must preserve app status");

    exec2.release_barrier_ip("10.253.1.1").await;
    wait_until(2000, "mgr2 drains after barrier release", || async {
        mgr2.in_flight_count().await == 0
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_9_cancel_queued_and_running_probes_on_app_and_server_delete() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    let exec = Arc::new(ControllableProbeExecutor::new());

    seed_remote_server_and_app(&pool, "srv-del-a", "10.253.2.1", "app-da-1", "da1", "running").await;
    seed_remote_server_and_app(&pool, "srv-del-a", "10.253.2.1", "app-da-2", "da2", "running").await;
    seed_remote_server_and_app(&pool, "srv-del-b", "10.253.2.2", "app-db-1", "db1", "running").await;
    seed_remote_server_and_app(&pool, "srv-del-b", "10.253.2.2", "app-db-2", "db2", "running").await;

    exec.set_ip_behavior("10.253.2.1", Duration::from_millis(10), MockSshOutcome::Ok("false\n".into())).await;
    exec.set_ip_behavior("10.253.2.2", Duration::from_millis(10), MockSshOutcome::Ok("false\n".into())).await;

    let mut cfg = StatusProbeConfig::from_env();
    cfg.max_concurrent_probes = 4;
    cfg.max_probes_per_server = 1;
    cfg.max_queued_probes = 6;
    cfg.queue_wait_timeout = Duration::from_secs(5);
    cfg.probe_timeout = Duration::from_secs(5);
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));
    let app = create_app(AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone()));

    // Case A: srv-del-a üzərində da-1 işləyir (barrier), da-2 növbədə gözləyir
    exec.add_barrier_ip("10.253.2.1").await;
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-da-1").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.2.1", 1).await;
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-da-2").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    wait_until(2000, "app-da-2 enters queue", || async {
        probe_mgr.queued_probes_count() == 1
    })
    .await;

    // Gözləyən app-da-2 silinir -> növbədən dərhal ləğv edilir
    let del2 = app.clone().oneshot(Request::builder().method(Method::DELETE).uri("/api/applications/app-da-2").header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(del2.status(), StatusCode::ACCEPTED);
    wait_until(2000, "deleted queued app-da-2 cancels immediately", || async {
        probe_mgr.queued_probes_count() == 0
    })
    .await;

    // İşləyən app-da-1 silinir -> aktiv probe ləğv edilir
    let del1 = app.clone().oneshot(Request::builder().method(Method::DELETE).uri("/api/applications/app-da-1").header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(del1.status(), StatusCode::ACCEPTED);
    exec.release_barrier_ip("10.253.2.1").await;
    wait_until(2000, "deleted running app-da-1 clears in_flight", || async {
        probe_mgr.in_flight_count().await == 0
    })
    .await;
    assert_eq!(exec.inspect_calls_for_ip("10.253.2.1").await, 1, "Cancelled queued app-da-2 must NEVER run SSH probe");

    // Case B: Server silinəndə həm işləyən (db-1), həm gözləyən (db-2) ləğv olunur
    exec.add_barrier_ip("10.253.2.2").await;
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-db-1").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.2.2", 1).await;
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-db-2").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    wait_until(2000, "app-db-2 enters queue", || async {
        probe_mgr.queued_probes_count() == 1
    })
    .await;

    let del_srv = app.clone().oneshot(Request::builder().method(Method::DELETE).uri("/api/servers/srv-del-b").header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(del_srv.status(), StatusCode::OK);
    wait_until(2000, "server deletion cancels all queued and active probes", || async {
        probe_mgr.in_flight_count().await == 0
            && probe_mgr.queued_probes_count() == 0
            && probe_mgr.active_probes_count() == 0
    })
    .await;
    assert_eq!(exec.inspect_calls_for_ip("10.253.2.2").await, 1, "Cancelled queued app-db-2 must NEVER run SSH probe after server deletion");

    exec.release_barrier_ip("10.253.2.2").await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_c2_10_stale_cleanup_isolation_and_c2_11_active_server_semaphore_eviction() {
    // Part 1: hər iki task per-IP barrierdə deterministic saxlanır -> task 1 bitib cleanup etdikdə task 2-nin in_flight qorunması sübut olunur.
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    let exec = Arc::new(ControllableProbeExecutor::new());

    seed_remote_server_and_app(&pool, "srv-tid-1", "10.253.4.1", "app-tid", "tid-app", "running").await;
    exec.set_ip_behavior("10.253.4.1", Duration::from_millis(5), MockSshOutcome::Ok("false\n".into())).await;
    exec.add_barrier_ip("10.253.4.1").await;

    let mut cfg = StatusProbeConfig::from_env();
    cfg.max_concurrent_probes = 6;
    cfg.max_probes_per_server = 1;
    cfg.max_queued_probes = 6;
    cfg.max_tracked_servers = 2;
    cfg.probe_timeout = Duration::from_secs(5);
    cfg.queue_wait_timeout = Duration::from_secs(5);
    let probe_mgr = Arc::new(StatusProbeManager::with_config(cfg));
    let app = create_app(AppState::new_with_probe_manager(pool.clone(), exec.clone(), Arc::new(AuthConfig::default()), probe_mgr.clone()));

    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-tid").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.4.1", 1).await;

    probe_mgr.remove_app("app-tid").await;
    sqlx::query(
        "INSERT OR REPLACE INTO servers (id, name, ip, ssh_user, ssh_key, host_key_status, host_key_public) \
         VALUES ('srv-tid-2', 'srv-tid-2', '10.253.4.2', 'root', '-----BEGIN OPENSSH PRIVATE KEY-----\ntest\n-----END OPENSSH PRIVATE KEY-----\n', 'trusted', 'ssh-ed25519 AAAAtest')"
    ).execute(&pool).await.unwrap();
    sqlx::query("UPDATE applications SET server_id = 'srv-tid-2' WHERE id = 'app-tid'").execute(&pool).await.unwrap();
    exec.set_ip_behavior("10.253.4.2", Duration::from_millis(5), MockSshOutcome::Ok("true\n".into())).await;
    exec.add_barrier_ip("10.253.4.2").await;

    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-tid").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.4.2", 1).await;

    // İndi YALNIZ köhnə task 1 buraxılır (remove_app onu ləğv etdiyi üçün dropped/cancelled çıxır); task 2 hələ 10.253.4.2 barrierində saxlanır!
    exec.release_barrier_ip("10.253.4.1").await;
    wait_until(2000, "task 1 finishes active slot while task 2 remains held", || async {
        probe_mgr.active_probes_count() == 1
    })
    .await;
    assert_eq!(probe_mgr.in_flight_count().await, 1, "Stale task 1 cleanup MUST NOT remove active task 2 in_flight entry");

    exec.release_barrier_ip("10.253.4.2").await;
    exec.wait_completed_ip("10.253.4.2", 1).await;
    wait_until(2000, "task 2 cleans up in_flight after barrier release", || async {
        probe_mgr.in_flight_count().await == 0
    })
    .await;

    // Part 2: Aktiv server semaphore eviction zamanı per-server limit (=1) qorunmalıdır
    seed_remote_server_and_app(&pool, "srv-hot", "10.253.5.1", "app-hot-1", "hot1", "running").await;
    seed_remote_server_and_app(&pool, "srv-hot", "10.253.5.1", "app-hot-2", "hot2", "running").await;
    exec.set_ip_behavior("10.253.5.1", Duration::from_millis(10), MockSshOutcome::Ok("true\n".into())).await;
    exec.add_barrier_ip("10.253.5.1").await;

    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-hot-1").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    exec.wait_entered_ip("10.253.5.1", 1).await;

    // 5 başqa serverdə probe icra edib max_tracked_servers=2 cache eviction-u sıxışdırırıq
    for i in 0..5 {
        let sid = format!("srv-cold-{}", i);
        let aid = format!("app-cold-{}", i);
        let ip = format!("10.253.6.{}", i + 1);
        seed_remote_server_and_app(&pool, &sid, &ip, &aid, &format!("cold-{}", i), "stopped").await;
        exec.set_ip_behavior(&ip, Duration::from_millis(5), MockSshOutcome::Ok("true\n".into())).await;
        let _ = app.clone().oneshot(
            Request::builder().method(Method::POST).uri(format!("/api/applications/{}/refresh-status", aid)).header(header::COOKIE, &cookie).header("X-MD-CSRF", "1").body(Body::empty()).unwrap()
        ).await.unwrap();
    }

    // Eviction baş versə belə aktiv srv-hot semaphore-u qorunmalıdır; app-hot-2 ssh-a paralel girməməlidir!
    let _ = app.clone().oneshot(Request::builder().method(Method::GET).uri("/api/applications/app-hot-2").header(header::COOKIE, &cookie).body(Body::empty()).unwrap()).await.unwrap();
    wait_until(2000, "app-hot-2 queues behind protected srv-hot semaphore", || async {
        probe_mgr.queued_probes_count() == 1
    })
    .await;
    assert_eq!(
        exec.calls_for_ip("10.253.5.1").await,
        1,
        "Active server semaphore MUST NOT be evicted and replaced while app-hot-1 holds it!"
    );

    exec.release_barrier_ip("10.253.5.1").await;
    exec.wait_completed_ip("10.253.5.1", 2).await;
    wait_until(2000, "both srv-hot probes complete cleanly", || async {
        probe_mgr.in_flight_count().await == 0 && exec.calls_for_ip("10.253.5.1").await == 2
    })
    .await;

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn remote_delete_rejects_duplicate_then_recovers_after_ssh_denial() {
    let (pool, dir) = setup_isolated_db().await;
    let cookie = create_admin_cookie(&pool).await;
    let exec = Arc::new(ControllableProbeExecutor::new());
    let ip = "10.253.9.1";
    seed_remote_server_and_app(&pool, "box", ip, "deleting", "demo", "running").await;
    exec.set_ip_behavior(ip, Duration::ZERO, MockSshOutcome::Fail(1, "denied".into())).await;
    exec.set_barrier_ip(Some(ip)).await;
    let app = create_app(AppState::new_with_probe_manager(pool.clone(), exec.clone(),
        Arc::new(AuthConfig::default()), Arc::new(StatusProbeManager::new())));
    let req = |method, suffix: &str| Request::builder().method(method)
        .uri(format!("/api/applications/deleting{}",suffix)).header(header::COOKIE,&cookie)
        .header("X-MD-CSRF","1").body(Body::empty()).unwrap();
    let result = app.clone().oneshot(req(Method::DELETE,"")).await.unwrap();
    assert_eq!(result.status(),StatusCode::ACCEPTED);
    wait_until(2000, "ssh entered", || async { exec.calls_for_ip(ip).await == 1 }).await;
    assert_eq!(app.clone().oneshot(req(Method::DELETE,"")).await.unwrap().status(),StatusCode::CONFLICT);
    assert_eq!(app.clone().oneshot(req(Method::POST,"/stop")).await.unwrap().status(),StatusCode::CONFLICT);
    exec.release_barrier_ip(ip).await;
    wait_until(2000,"failed deletion",|| async {
        sqlx::query_scalar::<_,bool>("SELECT status='delete_failed' AND runtime_error LIKE '%denied%' FROM applications WHERE id='deleting'")
            .fetch_one(&pool).await.unwrap()
    }).await;
    assert_eq!(app.clone().oneshot(req(Method::POST,"/restart")).await.unwrap().status(),StatusCode::CONFLICT);
    exec.set_ip_behavior(ip,Duration::ZERO,MockSshOutcome::Ok(String::new())).await;
    assert_eq!(app.oneshot(req(Method::DELETE,"")).await.unwrap().status(),StatusCode::ACCEPTED);
    wait_until(2000,"confirmed deletion",|| async {
        sqlx::query_scalar::<_,i64>("SELECT COUNT(*) FROM applications WHERE id='deleting'").fetch_one(&pool).await.unwrap()==0
    }).await;
    assert_eq!(exec.calls_for_ip(ip).await,2);
    pool.close().await;
    let _ = std::fs::remove_dir_all(dir);
}
